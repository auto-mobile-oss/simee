//! `-backend container` (#210): Android's own programs in a container on the host's kernel, with no
//! virtual machine (`emu_container`; docs/android.md "Container backend"). The device is an AVD like any
//! other to the outside: its serial is `emulator-<console port>`, it is in the running instances, and a
//! console answers. What it runs is the pinned container image, not the AVD's system image. The hardware
//! emu gives a virtual machine (battery, camera, hinges) isn't there, and its commands say so.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use emu_container::cgroup::Limits;
use emu_container::launch::{self, AdbAuth, Display, GpuMode, Helper, IdMap, Spec};
use emu_container::{ImageRequest, image, probe::FsView, select};
use emu_vmm::pipe::fingerprint::{Fingerprint, FingerprintService};

use crate::container_audio::Audio;
use crate::container_net::Net;
use crate::container_screen::{Remote, Screen};
use crate::{args, console, container_hal, container_sensors, display_server, grpc, grpc_machine, instance};

/// `emu`'s hidden first argument: it is the container's helper then (`emu_container::helper`).
const HELPER: &str = "__container-helper";

/// Runs the helper when this process was started as one.
pub fn helper(args: &[String]) -> Option<ExitCode> {
    let [first, request @ ..] = args else { return None };
    (first == HELPER).then(|| {
        // It inherits the shutdown signals emu blocks, and Android would inherit them from it.
        crate::on_signal::unblock();
        emu_container::helper::main(request)
    })
}

/// The Android version of the pinned images, and its API level.
const ANDROID: (u32, u32) = (15, 35);

/// The console of a device in a container.
struct Console {
    avd_name: String,
    instance_id: Option<String>,
    stop: Arc<AtomicBool>,
    screen: Arc<Screen>,
    net: Arc<Net>,
    sensors: Arc<emu_vmm::pipe::sensors::Sensors>,
    fingerprint: Arc<Fingerprint>,
    audio: Arc<Audio>,
}

const COMMANDS: [(&str, &str); 16] = [
    ("help|h|?", "print a list of commands"),
    ("kill", "kill the emulator instance"),
    ("quit|exit", "quit control session"),
    ("ping", "check if the emulator is alive"),
    ("avd", "control virtual device execution"),
    ("event", "simulate hardware events"),
    ("geo", "Geo-location commands"),
    ("sensor", "manage emulator sensors"),
    ("finger", "manage emulator fingerprint"),
    ("rotate", "rotate the screen clockwise by 90 degrees"),
    ("network", "manage network settings"),
    ("gsm", "GSM related commands"),
    ("sms", "SMS related commands"),
    ("audio", "capture what plays, and set what the microphone hears"),
    ("proxy", "manage network proxy server settings"),
    ("redir", "manage port redirections"),
];

fn answered(result: Result<(), String>) -> String {
    result.map_or_else(|why| format!("KO: {why}"), |()| "OK".into())
}

impl console::Served for Console {
    fn command(&self, words: &[&str]) -> String {
        match words {
            [] => String::new(),
            ["help" | "h" | "?" | "help-verbose", ..] => {
                let lines: String = COMMANDS.iter().map(|(name, what)| format!("    {name:<16} {what}\r\n")).collect();
                format!("Android console commands:\r\n\r\n{lines}\r\nOK")
            }
            ["ping", ..] => "I am alive!\r\nOK".into(),
            ["avd", "name", ..] => format!("{}\r\nOK", self.avd_name),
            ["avd", "id", ..] => format!("{}\r\nOK", self.instance_id.as_ref().unwrap_or(&self.avd_name)),
            ["avd", "status", ..] => "virtual device is running\r\nOK".into(),
            ["avd", what, ..] => {
                format!("KO: 'avd {what}' isn't available on a device in a container (docs/android.md, \"Container backend\")")
            }
            ["event", event @ ..] => answered(self.screen.event(event)),
            ["sensor", sensor @ ..] => console::sensor(&self.sensors, None, sensor),
            ["finger", finger @ ..] => answered(match console::finger(&self.fingerprint, finger) {
                Ok(true) => Ok(()),
                Ok(false) => Err("the device's fingerprint reader isn't there yet: Android is still starting".into()),
                Err(usage) => Err(usage.into()),
            }),
            ["rotate", ..] => console::rotate(&self.sensors),
            ["audio", audio @ ..] => console::audio(&self.audio.tap, self.audio.tee.as_deref(), &self.audio.mic, audio),
            ["sms", sms @ ..] => console::sms(self.net.telephony(), sms),
            // The network's part, which it has only with a NAT.
            ["gsm", gsm @ ..] if gsm.first() != Some(&"data") => console::gsm(self.net.telephony(), gsm),
            ["geo", geo @ ..] => answered(self.screen.geo(geo)),
            [name, ..] if console::is_command(name) => self.net.command(words).unwrap_or_else(|| {
                format!("KO: '{name}' isn't available on a device in a container (docs/android.md, \"Container backend\")")
            }),
            _ => "KO: unknown command, try 'help'".into(),
        }
    }

    fn kill(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Where unpacked images are kept: beside the SDK's own, for every AVD.
fn images(sdk_root: Option<&Path>) -> Result<PathBuf> {
    Ok(sdk_root
        .context("-backend container keeps its image in the Android SDK's directory, and there is none (set ANDROID_HOME)")?
        .join("simee/container"))
}

/// Whether the guest draws with lavapipe instead of its image's SwiftShader: only when `-gpu` or, without it, the AVD
/// names lavapipe. A container has software drivers alone, so every other mode is SwiftShader.
fn wants_lavapipe(flag: Option<&str>, config: Option<&str>) -> bool {
    flag.or(config).is_some_and(|mode| matches!(mode, "lavapipe" | "swangle" | "angle_indirect"))
}

/// simee's lavapipe for Android, installed now when `fetch` allows it and it isn't there.
fn lavapipe(sdk_root: Option<&Path>, fetch: image::Fetch) -> Result<PathBuf> {
    let root = sdk_root.context("-gpu lavapipe keeps its driver in the Android SDK's directory, and there is none (set ANDROID_HOME)")?;
    let pin = emu_sdk::fork::guest_lavapipe_pin()?;
    if let Some(driver) = emu_sdk::fork::guest_lavapipe(root, &pin) {
        return Ok(driver);
    }
    if fetch == image::Fetch::Denied {
        anyhow::bail!(
            "Android's lavapipe isn't installed and downloading is off: pass -container-pull to fetch {} (about 21 MB)",
            pin.release
        );
    }
    let sdk = emu_sdk::Sdk::new(root.to_path_buf())?;
    Ok(sdk.install_guest_lavapipe(&pin, emu_sdk::renderer::host(), &emu_sdk::fork::lavapipe_base_url())?)
}

/// The system image an AVD made for a container names: the SDK's like it, which needn't be installed.
pub fn sysdir() -> String {
    let abi = if std::env::consts::ARCH == "aarch64" { "arm64-v8a" } else { std::env::consts::ARCH };
    format!("system-images/android-{}/default/{abi}", ANDROID.1)
}

/// Why this AVD can't be what the container runs.
fn refuse(avd: &emu_avd::Avd) -> Result<()> {
    let (android, api) = ANDROID;
    match avd.api_level().or_else(|| avd.named_api_level()) {
        Some(level) if level == api => Ok(()),
        level => anyhow::bail!(
            "-backend container runs Android {android} (API {api}), and {} is {}: use an API {api} AVD",
            avd.name,
            level.map_or("of an unknown API level".into(), |l| format!("API {l}"))
        ),
    }
}

/// `-accel-check -backend container`: whether this host can, and each thing it needs.
pub fn check() -> (bool, String) {
    let report = emu_container::probe::probe(&FsView);
    let head =
        if report.usable() { "a container can run Android on this host's kernel" } else { "this host can't run Android in a container" };
    (report.usable(), std::iter::once(head.to_owned()).chain(report.lines()).collect::<Vec<_>>().join("\n"))
}

/// A virtual machine is about to boot on a host without usable KVM: say what runs the guest instead (or that nothing does), and
/// that a container would be faster, or the one step that would let it be (`select::advice`). One line on stderr; nothing when
/// KVM works or there is nothing to add.
#[cfg(target_os = "linux")]
pub fn hint_without_kvm(env: &emu_avd::Env, name: &str, opts: &args::Opts) {
    let kvm = emu_kvm::open().and_then(|k| k.create_vm(0).map(drop));
    let Err(why) = kvm else { return };
    let Ok(avd) = opts.load_imageless(env, name) else { return };
    let denied = matches!(why, emu_kvm::Error::Access(emu_kvm::AccessProblem::Denied { .. })).then(|| why.to_string());
    let advice = select::advice(&FsView, avd.get("abi.type").unwrap_or(""));
    if let Some(text) = no_kvm_line(denied.as_deref(), &own_cpu(), advice.as_deref()) {
        eprintln!("{text}");
    }
}

/// What runs a guest on this host when KVM can't: simee's own CPU, or the reason nothing does.
#[cfg(target_os = "linux")]
fn own_cpu() -> Result<&'static str, String> {
    #[cfg(soft)]
    return emu_vmm::hv::x86::soft_usable().map(|()| "simee's own x86-64 CPU").map_err(|e| e.to_string());
    #[cfg(all(hv, not(soft)))]
    return match crate::instance::arm_cpu_is_emulated() {
        Ok(true) => Ok("simee's own arm64 CPU"),
        Ok(false) => {
            Err(format!("an arm64 guest runs on KVM only here; {} = interpreter picks simee's own CPU", emu_vmm::hv::arm::CPU_VAR))
        }
        Err(e) => Err(format!("{e:#}")),
    };
    #[cfg(not(any(soft, hv)))]
    Err("this host has no CPU to run a guest on".into())
}

/// [`hint_without_kvm`]'s text. `denied` is the fix for a `/dev/kvm` this user can't open, and comes first: with it, KVM
/// is one step away. `cpu` is what runs the guest otherwise.
#[cfg(target_os = "linux")]
fn no_kvm_line(denied: Option<&str>, cpu: &std::result::Result<&str, String>, advice: Option<&str>) -> Option<String> {
    let mut line = String::from("emu: no usable KVM on this host");
    if let Some(fix) = denied {
        line.push_str(&format!(". The fastest fix: {fix} Without it"));
    }
    match (cpu, advice) {
        (Ok(cpu), Some(advice)) => line.push_str(&format!(", the guest runs on {cpu}, far slower than a container: {advice}")),
        (Ok(cpu), None) if denied.is_some() => line.push_str(&format!(", the guest runs on {cpu}")),
        (Err(why), Some(advice)) => line.push_str(&format!(", and the virtual machine can't boot ({why}); {advice}")),
        (Err(why), None) if denied.is_some() => line.push_str(&format!(", the virtual machine can't boot ({why})")),
        _ => return None,
    }
    Some(line)
}

/// The AVD's screen, as the container's display.
fn display(avd: &emu_avd::Avd) -> Display {
    let (width, height, dpi) = avd.lcd();
    Display { width, height, dpi, fps: Some(avd.vsync_hz()) }
}

/// `-dry-run`: what a boot would run, and what it would download first. It writes nothing.
pub fn dry_run(env: &emu_avd::Env, name: &str, opts: &args::Opts) -> Result<ExitCode> {
    let avd = opts.load_imageless(env, name)?;
    refuse(&avd)?;
    let (usable, host) = check();
    let cache = images(avd.sdk_root.as_deref())?;
    let (img, pin) = image::pinned(ANDROID.0, std::env::consts::ARCH).context("no container image for this host")?;
    let paths = image::paths(&cache, img, pin);
    let step = image::next_step(&paths, pin, image::Fetch::Allowed)?;
    let driver = if wants_lavapipe(opts.gpu.as_deref(), avd.get("hw.gpu.mode")) {
        let pin = emu_sdk::fork::guest_lavapipe_pin()?;
        let there = avd.sdk_root.as_deref().and_then(|root| emu_sdk::fork::guest_lavapipe(root, &pin)).is_some();
        Some((pin.release, there))
    } else {
        None
    };
    // As the boot would without leave to download.
    let needs = step == image::Step::Pull || driver.as_ref().is_some_and(|(_, there)| !there);
    println!("{}", plan_text(&avd, opts, &paths.rootfs, (step, pin.layer_size), driver.as_ref().map(|(r, there)| (r.as_str(), *there))));
    println!("{host}");
    if needs && !opts.container_pull {
        eprintln!("emu: a boot needs -container-pull for what isn't downloaded yet");
    }
    Ok(if usable && (!needs || opts.container_pull) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// [`dry_run`]'s lines about the device: `step` is what its image needs, with the size of a download, and `driver`
/// the lavapipe release a guest draws with and whether it is there.
fn plan_text(avd: &emu_avd::Avd, opts: &args::Opts, rootfs: &Path, step: (image::Step, u64), driver: Option<(&str, bool)>) -> String {
    let image = match step {
        (image::Step::Ready, _) => "ready".to_owned(),
        (image::Step::Unpack, _) => "downloaded, unpacked by the boot".into(),
        (image::Step::Pull, size) => format!("not here: a {} MB download", size / 1_000_000),
    };
    let screen = display(avd);
    let or = |limit: Option<String>, none: &str| limit.unwrap_or_else(|| none.into());
    [
        ("backend", "container".to_owned()),
        ("android", format!("{} (API {})", ANDROID.0, ANDROID.1)),
        ("image", format!("{} ({image})", rootfs.display())),
        ("data", avd.dir.join("simee/container").display().to_string()),
        ("screen", format!("{}x{} at {} dpi, {} Hz", screen.width, screen.height, screen.dpi, avd.vsync_hz())),
        (
            "graphics",
            match driver {
                None => "SwiftShader, on the CPU".into(),
                Some((release, there)) => format!("{release}, on the CPU ({})", if there { "ready" } else { "not here: a 21 MB download" }),
            },
        ),
        ("memory", or(opts.memory_mb.map(|mb| format!("at most {mb} MB")), "no limit")),
        ("processors", or(opts.cores.map(|n| format!("at most the time of {n}")), "no limit")),
    ]
    .map(|(what, value)| format!("{what}: {value}"))
    .join("\n")
}

/// Whether init's arguments can set the property `key`; another is set by a script of simee's (`Spec::setprops`).
fn init_argument(key: &str) -> bool {
    key.starts_with("ro.") || key.starts_with("androidboot.")
}

/// `-prop`'s other names, each once.
fn setprops(asked: &[(String, String)]) -> Vec<(String, String)> {
    last_wins(asked).into_iter().filter(|(key, _)| !init_argument(key)).collect()
}

/// `asked` with one value for each name, the last one asked for, as the virtual machine's boot has it.
fn last_wins(asked: &[(String, String)]) -> Vec<(String, String)> {
    let mut kept: Vec<(String, String)> = Vec::new();
    for (key, value) in asked {
        match kept.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1.clone_from(value),
            None => kept.push((key.clone(), value.clone())),
        }
    }
    kept
}

/// What tools read to know the device is an emulator and which one: AutoMobile turns its accessibility service on
/// through settings only there, and the image, made for servers, says neither.
fn props(name: &str, asked: &[(String, String)]) -> Vec<String> {
    let mut props = vec!["ro.kernel.qemu=1".to_owned()];
    // `-prop`: init turns `ro.*` and `androidboot.*` arguments into properties.
    props.extend(last_wins(asked).iter().filter(|(key, _)| init_argument(key)).map(|(key, value)| format!("{key}={value}")));
    // An argument of `/init` holds no spaces, which a name made by hand may have.
    if !name.contains(char::is_whitespace) {
        props.push(format!("androidboot.qemu.avd_name={name}"));
    }
    props
}

/// Boots the AVD in a container and runs it until it ends, the console's `kill` or a signal.
pub fn boot(
    env: &emu_avd::Env,
    name: &str,
    opts: &args::Opts,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: Instant,
) -> Result<ExitCode> {
    let avd = opts.load_imageless(env, name)?;
    let abi = avd.get("abi.type").unwrap_or("");
    let other = || Err("another backend".to_owned());
    select::choose(Some(select::Backend::Container), abi, other(), other())?;
    refuse(&avd)?;
    opts.warn_ignored();

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        std::thread::Builder::new().name("stop-watch".into()).spawn(move || {
            let asked = || stop.store(true, Ordering::SeqCst);
            if let Some((sig, _)) = crate::on_signal::watch(&signals, Duration::from_secs(10), asked, || false) {
                // The container goes with this process (`emu_container::helper`).
                eprintln!("emu: exiting without waiting for the container");
                std::process::exit(crate::on_signal::exit_code(sig));
            }
        })?;
    }

    instance::ensure_adb_key();
    let state = emu_avd::private::private_state_dir(&avd.dir)?;
    let (console_port, _claim) = instance::claim_ports(opts, &state)?;
    let adb_port = opts.adb_port.unwrap_or(console_port + 1);
    let idmap = IdMap::for_host(&FsView, rustix::process::getegid().as_raw())?;
    let helper = Helper { program: std::env::current_exe().context("finding emu's own file")?, prefix: vec![HELPER.into()] };
    let arch = std::env::consts::ARCH;
    let cache = images(avd.sdk_root.as_deref())?;
    let fetch = if opts.container_pull { image::Fetch::Allowed } else { image::Fetch::Denied };
    if opts.gpu.as_deref() == Some("host") {
        eprintln!("emu: a container has no host GPU yet: it draws in software");
    }
    let vulkan =
        wants_lavapipe(opts.gpu.as_deref(), avd.get("hw.gpu.mode")).then(|| lavapipe(avd.sdk_root.as_deref(), fetch)).transpose()?;
    let at = Instant::now();
    let paths =
        emu_container::ensure_image(&ImageRequest { cache: &cache, android: ANDROID.0, arch, fetch, idmap: &idmap, helper: &helper })?;
    if opts.verbose || at.elapsed() > Duration::from_secs(2) {
        eprintln!("emu: the container's image is ready ({:.1}s)", at.elapsed().as_secs_f64());
    }
    let (img, _) = image::pinned(ANDROID.0, arch).context("no container image for this host")?;
    let keys = emu_avd::adbkey::android_dir().context("no home directory for adb's key")?;
    let screen = Arc::new(Screen::create(&state, display(&avd))?);
    let sensors = container_sensors::of(&avd);
    let fingerprint = Arc::new(Fingerprint::default());
    let net = Arc::new(Net::new(opts)?);
    let audio = Arc::new(Audio::new(|tap| console::audio_tee(&avd.dir, tap)));
    let spec = Spec {
        dir: state.join("container"),
        rootfs: paths.rootfs,
        entrypoint: img.entrypoint.iter().map(|s| (*s).to_owned()).collect(),
        display: display(&avd),
        gpu: GpuMode::Guest,
        props: props(&avd.name, &opts.props),
        setprops: setprops(&opts.props),
        adb_port,
        adb_auth: AdbAuth::host_keys(&keys)?,
        // To compare with: whatever tool the host has.
        nat: std::env::var("EMU_NET").as_deref() != Ok("pasta"),
        screen: Some(screen.file().to_owned()),
        sensors: Some(container_sensors::serve(&state, sensors.clone())?),
        radio: Some(container_hal::serve(
            &state,
            "radio",
            launch::RADIO_PROGRAM,
            "qemud:gsm",
            emu_vmm::pipe::gsm::GsmService { telephony: net.telephony().clone() },
        )?),
        fingerprint: Some(container_hal::serve(
            &state,
            "fingerprint",
            launch::FINGERPRINT_PROGRAM,
            "qemud:fingerprintlisten",
            FingerprintService { fingerprint: fingerprint.clone() },
        )?),
        audio: Some(audio.serve(&state)?),
        vulkan,
        limits: Limits { memory: opts.memory_mb.map(|mb| mb.saturating_mul(1 << 20)), cpus: opts.cores },
    };
    if opts.wipe_data {
        launch::remove_tree(&idmap, Some(&helper), &spec.dir)?;
    }
    let plan = launch::plan(&spec, &FsView, idmap, helper)?;
    if opts.verbose {
        eprintln!("emu: container network: {:?}\nemu: container init: {}", plan.net.uplink, plan.init.join(" "));
    }
    let console = Console {
        avd_name: avd.name.clone(),
        instance_id: opts.instance_id.clone(),
        stop: stop.clone(),
        screen: screen.clone(),
        net: net.clone(),
        sensors,
        fingerprint,
        audio: audio.clone(),
    };
    console::serve(console_port, console)?;
    if let Some(spec) = &opts.report_console {
        crate::report_console::report(spec, console_port).map_err(anyhow::Error::msg)?;
    }
    let log = state.join("container.log");
    let mut container = launch::start(&plan, &log)?;
    match container.take_tap() {
        #[cfg(target_os = "linux")]
        Some(tap) => net.serve(tap)?,
        _ => net.absent(),
    }
    let is_booted = Arc::new(AtomicBool::new(false));
    let extra = crate::start_grpc(opts, || services(opts, &spec, &audio, &screen, &is_booted)) + "backend=container\n";
    // Removed as it goes out of scope, on every way out of here.
    let _advert = console::Advertisement::write(&avd.name, &avd.dir, console_port, adb_port, opts.instance_id.as_deref(), &extra);
    let _display = display_server::start(&avd.dir, screen.frames(), screen.clone(), stop.clone());
    // On stdout: launchers watch for the first line and the `emulator-<port>` serial.
    println!("emu: {} on emulator-{console_port} (adb port {adb_port}), in a container", avd.name);
    let _ = std::thread::Builder::new().name("adb-announce".into()).spawn(move || {
        loop {
            crate::adb_announce_turn(
                || emu_vmm::pipe::adb::AdbService::follow_listing(console_port),
                || std::thread::sleep(crate::ADB_REANNOUNCE),
                || emu_vmm::pipe::adb::AdbService::announce_port(adb_port),
            );
        }
    });
    {
        let (stop, adb) = (stop.clone(), adb(avd.sdk_root.as_deref()));
        std::thread::Builder::new().name("boot-watch".into()).spawn(move || {
            let serial = format!("emulator-{console_port}");
            while !stop.load(Ordering::SeqCst) {
                if booted(&adb, &serial) {
                    is_booted.store(true, Ordering::Release);
                    println!("emu: boot completed in {:.1}s", launched.elapsed().as_secs_f64());
                    screen.run(&adb, &serial, &stop);
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })?;
    }
    let ended = loop {
        if stop.load(Ordering::SeqCst) {
            container.kill()?;
            break None;
        }
        if !container.running() {
            break Some(container.wait()?);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    stop.store(true, Ordering::SeqCst);
    console::remove_audio_tee_ring(&avd.dir);
    match ended {
        // Android's own power-off ends its pid 1 with the container.
        Some(status) if !status.success() => {
            eprintln!("emu: the container ended: {status} (its log is {})", log.display());
            Ok(ExitCode::FAILURE)
        }
        _ => Ok(ExitCode::from(u8::try_from(crate::on_signal::stopped_code()).unwrap_or(u8::MAX))),
    }
}

/// What gRPC reaches.
fn services(opts: &args::Opts, spec: &Spec, audio: &Audio, screen: &Arc<Screen>, booted: &Arc<AtomicBool>) -> grpc::Services {
    let remote = Arc::new(Remote::new(screen.clone()));
    let run = Arc::new(grpc_machine::Machine { booted: booted.clone() });
    let mut services = grpc::Services::new(audio.tap.clone(), audio.inject.clone(), remote.clone(), remote, run);
    let host_cores = || std::thread::available_parallelism().map_or(0, |n| n.get() as u32);
    // No hypervisor, and without `-memory` no limit to name.
    services.vm_config = emu_proto::grpc::controller::VmConfiguration {
        hypervisor_type: 0,
        cpu_cores: opts.cores.unwrap_or_else(host_cores),
        ram_size_bytes: spec.limits.memory.unwrap_or(0),
    };
    let Display { width, height, dpi, .. } = spec.display;
    services.hardware_config = Arc::new(vec![
        ("hw.lcd.width".into(), width.to_string()),
        ("hw.lcd.height".into(), height.to_string()),
        ("hw.lcd.density".into(), dpi.to_string()),
    ]);
    services
}

/// Whether Android says it has booted.
fn booted(adb: &Path, serial: &str) -> bool {
    let args = ["-s", serial, "shell", "getprop", "sys.boot_completed"];
    crate::authorize::run(adb, &args, Duration::from_secs(5)).is_ok_and(|out| out.trim() == "1")
}

/// The SDK's adb, else the one on `PATH`.
fn adb(sdk_root: Option<&Path>) -> PathBuf {
    let sdk = sdk_root.map(|r| sim_core::exe::in_dir(&r.join("platform-tools"), "adb", sim_core::exe::Os::HOST));
    sdk.filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("adb"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use console::Served as _;

    fn console() -> Console {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir =
            std::env::temp_dir().join(format!("emu-container-console-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).expect("dir");
        let screen = Screen::create(&dir, Display { width: 4, height: 4, dpi: 160, fps: None }).expect("screen");
        std::fs::remove_dir_all(&dir).expect("its file stays open");
        Console {
            avd_name: "Test_AVD".into(),
            instance_id: None,
            stop: Arc::default(),
            screen: Arc::new(screen),
            net: Arc::default(),
            sensors: Arc::default(),
            fingerprint: Arc::default(),
            audio: Arc::new(Audio::new(|_| None)),
        }
    }

    #[test]
    fn the_console_names_the_device_and_says_what_a_container_lacks() {
        let c = console();
        assert_eq!(c.command(&["ping"]), "I am alive!\r\nOK");
        assert_eq!((c.command(&["avd", "name"]), c.command(&["avd", "id"])), ("Test_AVD\r\nOK".into(), "Test_AVD\r\nOK".into()));
        let named = Console { instance_id: Some("farm-7".into()), ..console() };
        assert_eq!(named.command(&["avd", "id"]), "farm-7\r\nOK");
        for hardware in ["fold", "power"] {
            let reply = c.command(&[hardware, "x"]);
            assert!(reply.starts_with("KO: ") && reply.contains("in a container"), "{hardware}: never a false OK: {reply}");
        }
        assert!(c.command(&["gsm", "status"]).starts_with("gsm voice state: home"));
        assert!(c.command(&["gsm", "call", "5551234"]).starts_with("KO: "), "the guest hasn't turned its radio on");
        let early = c.command(&["finger", "touch", "1"]);
        assert!(early.starts_with("KO: ") && early.contains("starting"), "never a false OK: {early}");
        assert!(c.command(&["finger", "touch", "0"]).starts_with("KO: usage"));
        assert_eq!(c.command(&["audio", "mic", "silence"]), "KO: this device has no sound card to feed", "Android hasn't booted");
        assert_eq!(c.command(&["sms", "send", "5551234", "hello"]), "OK");
        assert_eq!(c.command(&["network", "delay", "50"]), "OK");
        let snapshot = c.command(&["avd", "snapshot", "save", "x"]);
        assert!(snapshot.starts_with("KO: 'avd snapshot'") && snapshot.contains("in a container"), "{snapshot}");
        let early = c.command(&["event", "send", "EV_KEY:102:1"]);
        assert!(early.starts_with("KO: ") && early.contains("starting"), "no guest yet: {early}");
        assert!(c.command(&["geo", "fix", "1", "2"]).contains("starting"));
        assert!(c.command(&["event", "send", "EV_KEY:nope:1"]).contains("unknown key"));
        assert_eq!(c.command(&["frobnicate"]), "KO: unknown command, try 'help'");
        assert_eq!((props("box", &[]).len(), props("my box", &[]).len()), (2, 1), "a name with a space is left out");
        let asked = [("ro.hwui.use_vulkan".to_owned(), "false".to_owned()), ("debug.x".to_owned(), "1".to_owned())];
        assert!(props("box", &asked).contains(&"ro.hwui.use_vulkan=false".to_owned()));
        assert_eq!(props("box", &asked).len(), 3, "a name init can't take from its arguments is left out");
        assert_eq!(setprops(&asked), [("debug.x".to_owned(), "1".to_owned())]);
        let twice = [
            ("ro.x".to_owned(), "a".to_owned()),
            ("debug.y".to_owned(), "1".to_owned()),
            ("ro.x".to_owned(), String::new()),
            ("debug.y".to_owned(), "2".to_owned()),
        ];
        assert!(
            props("box", &twice).contains(&"ro.x=".to_owned()) && !props("box", &twice).contains(&"ro.x=a".to_owned()),
            "the last ro.x"
        );
        assert_eq!(setprops(&twice), [("debug.y".to_owned(), "2".to_owned())], "the last debug.y");
        let help = c.command(&["help"]);
        assert!(help.contains("avd") && help.contains("finger") && !help.contains("fold"), "{help}");
        c.kill();
        assert!(c.stop.load(Ordering::SeqCst));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_no_kvm_line_names_the_cpu_that_runs_the_guest_and_a_denied_device_first() {
        let own = Ok("simee's own x86-64 CPU");
        let line = no_kvm_line(None, &own, Some("a container would help")).expect("line");
        assert!(line.contains("runs on simee's own x86-64 CPU") && line.ends_with("a container would help"), "{line}");
        let none = Err("an arm64 guest runs on KVM only here".to_owned());
        let line = no_kvm_line(None, &none, Some("a container would help")).expect("line");
        assert!(line.contains("can't boot") && !line.contains("runs on simee's own"), "{line}");
        let line = no_kvm_line(Some("Add yourself to the `kvm` group."), &own, Some("a container")).expect("line");
        assert!(line.find("Add yourself").expect("fix") < line.find("a container").expect("advice"), "{line}");
        assert_eq!(no_kvm_line(None, &own, None), None, "nothing to add");
        assert!(no_kvm_line(Some("fix."), &none, None).expect("line").contains("can't boot"));
    }

    #[test]
    fn only_the_hidden_argument_is_the_helper() {
        for args in [vec![], vec!["-avd".to_owned(), HELPER.to_owned()], vec!["-help".to_owned()]] {
            assert!(helper(&args).is_none(), "{args:?}");
        }
    }

    #[test]
    fn only_a_named_lavapipe_replaces_the_images_driver() {
        for (flag, config, want) in [
            (None, None, false),
            (None, Some("auto"), false),
            (None, Some("lavapipe"), true),
            (Some("lavapipe"), Some("host"), true),
            (Some("swiftshader_indirect"), Some("lavapipe"), false),
            (Some("host"), None, false),
        ] {
            assert_eq!(wants_lavapipe(flag, config), want, "{flag:?} {config:?}");
        }
        let empty = std::env::temp_dir().join(format!("emu-no-lavapipe-{}", std::process::id()));
        let refused = lavapipe(Some(&empty), image::Fetch::Denied).expect_err("nothing there").to_string();
        assert!(refused.contains("-container-pull") && refused.contains("android-lavapipe-"), "{refused}");
    }

    #[test]
    fn an_avd_made_for_a_container_is_one_it_runs() {
        let root = std::env::temp_dir().join(format!("emu-container-avd-{}", std::process::id()));
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let opts = args::Opts { memory_mb: Some(3072), ..Default::default() };
        let make = |name: &str, sysdir: &str| {
            env.create_avd(&emu_avd::NewAvd::for_image(name, sysdir)).expect("create");
            opts.load_imageless(&env, name).expect("load")
        };
        let avd = make("box", &sysdir());
        refuse(&avd).expect("its own");
        let newer = refuse(&make("newer", "system-images/android-36/default/x86_64")).expect_err("another Android").to_string();
        assert!(newer.contains("newer is API 36") && newer.contains("API 35 AVD"), "{newer}");

        let missing = plan_text(&avd, &opts, Path::new("/c/rootfs"), (image::Step::Pull, 730_000_000), Some(("rel-1", false)));
        for line in [
            "image: /c/rootfs (not here: a 730 MB download)",
            "graphics: rel-1, on the CPU (not here: a 21 MB download)",
            "memory: at most 3072 MB",
            "processors: no limit",
        ] {
            assert!(missing.lines().any(|l| l == line), "{line} in {missing}");
        }
        let ready = plan_text(&avd, &opts, Path::new("/c/rootfs"), (image::Step::Ready, 0), None);
        assert!(ready.contains("/c/rootfs (ready)") && ready.contains("SwiftShader"), "{ready}");
        assert!(!avd.dir.join("simee").exists(), "a plan writes nothing");
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn images_need_an_sdk() {
        assert_eq!(images(Some(Path::new("/sdk"))).expect("dir"), Path::new("/sdk/simee/container"));
        assert!(images(None).expect_err("none").to_string().contains("ANDROID_HOME"));
    }
}
