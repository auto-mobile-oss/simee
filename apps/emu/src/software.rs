//! Booting an x86_64 AVD on a Linux host. The guest runs on simee's own x86 board, in this process
//! (`emu_vmm::x86::android`, #4791): on KVM where `/dev/kvm` is usable, and on simee's own x86-64 CPU
//! (`emu_x86soft`, #4827) without it and with `-accel off`. The console port, `display.sock` and adb work as on a Mac.
//!
//! There is nothing else: a host where neither can run the guest gets an error before anything is started ([`cannot_run`]).
//! `EMU_X86_BOARD=native` is KVM or nothing, and `EMU_X86_CPU=soft` simee's own CPU even beside a usable KVM. v0.6.0 was the
//! last release that could run the guest in QEMU (#4841), and what asked for that ends the start too ([`refuse_qemu`]).
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use emu_vmm::hv::x86::{CODE_CACHE_VAR, CPU_VAR, Cpu, Engine, SoftError, code_cache_mb, set_code_cache_mb};

use crate::{args, console, display_server, fold, instance};

/// Names the board: `native`, simee's own on KVM alone. Unset, it is simee's own on whatever CPU can run it.
const BOARD_VAR: &str = "EMU_X86_BOARD";

/// Named the QEMU to run guests in, up to v0.6.0.
const QEMU_VAR: &str = "EMU_QEMU";

/// Whether [`BOARD_VAR`]'s value `var` is `native`.
fn native_named(var: Option<&str>) -> std::result::Result<bool, String> {
    match var.map(str::trim) {
        None | Some("") => Ok(false),
        Some("native") => Ok(true),
        Some(other) => Err(format!("{BOARD_VAR}={other}: use native, or unset it")),
    }
}

/// The error for settings that asked for a guest in QEMU, `board` in [`BOARD_VAR`] or anything in [`QEMU_VAR`] (`qemu`). To
/// ignore them would run the guest on something else than was asked for.
fn no_qemu(board: Option<&str>, qemu: Option<&str>) -> std::result::Result<(), String> {
    let set = match (board.map(str::trim), qemu) {
        (Some("qemu"), _) => format!("{BOARD_VAR}=qemu"),
        (_, Some(path)) if !path.is_empty() => format!("{QEMU_VAR}={path}"),
        _ => return Ok(()),
    };
    let var = set.split('=').next().unwrap_or_default();
    Err(format!(
        "{set}: emu no longer runs guests in QEMU, and v0.6.0 was the last release that could. Unset {var}: the guest then runs on simee's own x86 board, on KVM or on simee's own x86-64 CPU"
    ))
}

/// What the environment says in `var`. A value that isn't UTF-8 counts as set.
fn env(var: &str) -> Option<String> {
    std::env::var_os(var).map(|v| v.to_string_lossy().into_owned())
}

/// [`no_qemu`] for this environment.
pub fn refuse_qemu() -> std::result::Result<(), String> {
    no_qemu(env(BOARD_VAR).as_deref(), env(QEMU_VAR).as_deref())
}

/// Why simee's own CPU runs the guest and not KVM.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WhySoft {
    /// [`CPU_VAR`] names it.
    Named,
    /// `-accel off`.
    AccelOff,
    /// KVM isn't usable: why, and how to fix it.
    NoKvm(String),
}

impl std::fmt::Display for WhySoft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WhySoft::Named => write!(f, "{CPU_VAR} is set"),
            WhySoft::AccelOff => f.write_str("-accel off"),
            WhySoft::NoKvm(why) => f.write_str(why.trim_end_matches('.')),
        }
    }
}

/// What runs a guest on simee's own board.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    Kvm,
    /// simee's own CPU, and why.
    Soft(Engine, WhySoft),
}

impl Pick {
    fn cpu(&self) -> Cpu {
        match self {
            Pick::Kvm => Cpu::Kvm,
            Pick::Soft(engine, _) => Cpu::Soft(*engine),
        }
    }
}

/// What [`CPU_VAR`] calls simee's own CPU with `engine`.
fn soft_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Translate => "soft",
        Engine::Interpret => "interpreter",
    }
}

/// Why simee's own CPU can't run a guest with translated code, and what is left then.
fn no_own_cpu(own: &SoftError) -> String {
    let own = own.to_string();
    format!(
        "simee's own x86-64 CPU can't run here: {}. v0.6.0 was the last release that could run the guest in QEMU instead",
        own.trim_end_matches('.')
    )
}

/// The error on a host where nothing can run the guest: why KVM doesn't, why simee's own CPU can't, and what to do about each.
fn cannot_run(kvm: &WhySoft, own: &SoftError) -> String {
    let kvm = match kvm {
        WhySoft::AccelOff => "-accel off turns it off, and without that option the guest runs on it where it is usable".to_owned(),
        why => why.to_string(),
    };
    format!("nothing here can run an x86_64 guest. KVM: {kvm}. And {}", no_own_cpu(own))
}

/// The CPU for `-accel` (`accel`: None is auto), a board named `native`, and the CPU that [`CPU_VAR`] asks for: KVM wherever that is
/// usable (`kvm`) and otherwise simee's own CPU, if that can run here (`own`). One asked for by name never turns into another,
/// `-accel on` is KVM or nothing, and the interpreter, which is many times slower, runs only when it is named.
fn pick_cpu(
    native: bool,
    cpu: Option<Cpu>,
    accel: Option<bool>,
    kvm: impl FnOnce() -> std::result::Result<(), String>,
    own: impl FnOnce() -> std::result::Result<(), SoftError>,
) -> std::result::Result<Pick, String> {
    if let Some(Cpu::Soft(engine)) = cpu {
        let asked = format!("{CPU_VAR}={}", soft_name(engine));
        return match accel {
            Some(true) => Err(format!("{asked} runs the guest on simee's own CPU, and -accel on is KVM or nothing: drop one of them")),
            // The interpreter makes no code, and does without what the host lacks.
            _ if engine == Engine::Interpret => Ok(Pick::Soft(engine, WhySoft::Named)),
            _ => own()
                .map(|()| Pick::Soft(engine, WhySoft::Named))
                .map_err(|why| format!("{asked}: {}. Without {CPU_VAR} the guest runs on KVM where that is usable", no_own_cpu(&why))),
        };
    }
    if cpu == Some(Cpu::Kvm) {
        return match accel {
            Some(false) => Err(format!("{CPU_VAR}=kvm runs the guest on KVM, and -accel off without it: drop one of them")),
            _ => kvm().map(|()| Pick::Kvm).map_err(|why| format!("{CPU_VAR}=kvm: {why}")),
        };
    }
    let without_kvm = |why: WhySoft| match own() {
        Ok(()) => Ok(Pick::Soft(Engine::Translate, why)),
        Err(own) => Err(cannot_run(&why, &own)),
    };
    match (native, accel) {
        (true, Some(false)) => {
            Err(format!("{BOARD_VAR}=native runs on KVM alone; drop -accel off, or unset {BOARD_VAR} to use simee's own CPU"))
        }
        (true, _) => kvm().map(|()| Pick::Kvm).map_err(|why| format!("{BOARD_VAR}=native: {why}")),
        (false, Some(false)) => without_kvm(WhySoft::AccelOff),
        (false, Some(true)) => kvm().map(|()| Pick::Kvm).map_err(|why| format!("-accel on: {why}")),
        (false, None) => match kvm() {
            Ok(()) => Ok(Pick::Kvm),
            Err(why) => without_kvm(WhySoft::NoKvm(why)),
        },
    }
}

/// [`pick_cpu`] for this host and environment.
fn pick_here(accel: Option<bool>) -> std::result::Result<Pick, String> {
    refuse_qemu()?;
    let cpu = emu_vmm::hv::x86::named_cpu().map_err(|e| e.to_string())?;
    pick_cpu(native_named(env(BOARD_VAR).as_deref())?, cpu, accel, kvm_device, emu_vmm::hv::x86::soft_usable)
}

/// `pick` for an image of API `api`, or why such a boot isn't worth starting.
///
/// API 29 has a 64-bit and a 32-bit zygote, and its `system_server` dies when the 32-bit one doesn't answer within about a
/// minute. simee's own CPU interprets 32-bit code, so that one takes minutes and Android restarts for as long as it is left to
/// (#6112, docs/android.md). Naming the CPU in [`CPU_VAR`] tries anyway.
fn for_image(api: Option<u32>, pick: Pick) -> std::result::Result<Pick, String> {
    match &pick {
        Pick::Soft(_, why) if api == Some(29) && *why != WhySoft::Named => Err(format!(
            "API 29 images don't finish booting without KVM: their 32-bit zygote starts too slowly on simee's own x86-64 CPU, which interprets 32-bit code, and Android restarts over and over. KVM: {why}. Use KVM, or a newer image (API 33 and 36 boot without it). {CPU_VAR}=soft tries anyway"
        )),
        _ => Ok(pick),
    }
}

/// What a boot of an API `api` image with `-accel` would put the guest on, for `-dry-run`. The error is the boot's own.
pub fn x86_board(accel: Option<bool>, api: Option<u32>) -> std::result::Result<instance::X86Board, String> {
    Ok(match pick_here(accel).and_then(|pick| for_image(api, pick))? {
        Pick::Kvm => instance::X86Board::Native,
        Pick::Soft(..) => instance::X86Board::Soft,
    })
}

/// The log's line about the CPU of a guest on simee's own board.
fn own_board_line(cpu: Cpu) -> &'static str {
    match cpu {
        Cpu::Kvm => "emu: guest CPU on KVM, on simee's own x86 board",
        Cpu::Soft(Engine::Translate) => "emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board",
        Cpu::Soft(Engine::Interpret) => "emu: guest CPU is simee's own x86-64 CPU, interpreted, not KVM, on simee's own x86 board",
    }
}

/// Has `start` start the guest on the CPU picked, once the log says which that is. Where there is none nothing starts: the
/// error comes before a disk, the renderer or the console is set up.
fn start_on<T>(pick: std::result::Result<Pick, String>, start: impl FnOnce(Cpu) -> Result<T>) -> Result<T> {
    let pick = pick.map_err(anyhow::Error::msg)?;
    eprintln!("{}", own_board_line(pick.cpu()));
    if pick.cpu() == Cpu::Soft(Engine::Translate) {
        eprintln!("emu: up to {} MiB of translated code ({CODE_CACHE_VAR})", code_cache_mb()?);
    }
    if let Pick::Soft(_, why) = &pick
        && *why != WhySoft::Named
    {
        eprintln!("emu: not on KVM, which is several times faster: {why}");
    }
    start(pick.cpu())
}

/// Whether a failed native boot is KVM's doing: the VM or a vCPU couldn't be made or set up. A
/// missing disk or a renderer that won't start isn't, and would fail without KVM too.
fn is_kvms(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<emu_kvm::Error>()) || e.to_string().starts_with("this host's KVM ")
}

/// Whether a stopped guest's fault is KVM's (it couldn't enter or run the guest) and not the
/// guest's own, such as a triple fault.
fn is_kvms_fault(fault: &str) -> bool {
    fault.contains("KVM") || fault.contains("entry failed (reason ")
}

/// The fault of a guest on `cpu` as it is printed: with the way around KVM when it is KVM's. `named` is [`BOARD_VAR`]'s value.
fn fault_text(fault: String, cpu: Cpu, named: Option<&str>) -> String {
    if cpu == Cpu::Kvm && is_kvms_fault(&fault) { without_kvm_hint(&fault, named) } else { fault }
}

/// `failure`, one of KVM's, with the way around KVM. `named` is [`BOARD_VAR`]'s value: `native` refuses
/// `-accel off`.
fn without_kvm_hint(failure: &str, named: Option<&str>) -> String {
    let unset = if native_named(named) == Ok(true) { format!(", with {BOARD_VAR} unset,") } else { String::new() };
    format!("{}; -accel off{unset} runs the guest on simee's own CPU, without KVM", failure.trim_end_matches('.'))
}

/// Runs the guest on simee's own board, on `cpu`, until it powers off, faults or is stopped, booting it again
/// when it resets; the exit code.
fn run_own(
    inst: &instance::Instance,
    opts: &args::Opts,
    cpu: Cpu,
    launched: std::time::Instant,
    stop: &Arc<AtomicBool>,
    fold: Option<&Arc<fold::Foldable>>,
) -> Result<i32> {
    let mut cfg = inst.x86_config(opts, launched, cpu)?;
    fold::announce_at_boot(&mut cfg.on_guest_event, fold);
    if opts.quit_after_boot.is_some() {
        let stopping = stop.clone();
        crate::quit_after_boot::start(inst.booted.clone(), stop.clone(), move || emu_vmm::request_stop(&stopping))?;
    }
    // Beside kernel load and VM setup, and once: a guest reboot finds the renderer up. Nothing
    // fallible runs between here and `run`, which claims it.
    inst.start_native_renderer(opts)?;
    let named = std::env::var(BOARD_VAR).ok();
    let drive = crate::drive::Drive::start(inst.avd_dir(), {
        let stop = stop.clone();
        move || emu_vmm::request_stop(&stop)
    });
    loop {
        let out = emu_vmm::x86::android::run_on(cpu, cfg, stop.clone()).map_err(|e| {
            if let Some(why) = drive.lost() {
                return anyhow::Error::msg(why);
            }
            if cpu == Cpu::Kvm && is_kvms(&e) { anyhow::Error::msg(without_kvm_hint(&format!("{e:#}"), named.as_deref())) } else { e }
        })?;
        // The machine is gone, so a first boot's disks are whole, booted or not.
        inst.new_disks.keep();
        let lost = drive.lost();
        if lost.is_some() {
            stop.store(true, Ordering::SeqCst);
        }
        if !matches!(out.reason, emu_vmm::StopReason::Reset) || stop.load(Ordering::SeqCst) {
            // Not on a reset: a capture goes on through a guest reboot. Writes out what is queued and
            // finishes a WAV's sizes.
            inst.audio_tap.stop();
        }
        if opts.verbose {
            crate::print_stopped(&out, inst.logcat.as_ref());
        }
        if let Some(why) = lost {
            emu_vmm::teardown_step(Some(crate::EXITING), opts.verbose);
            eprintln!("emu: {why}");
            return Ok(1);
        }
        match out.reason {
            emu_vmm::StopReason::Reset if !stop.load(Ordering::SeqCst) => {
                emu_vmm::teardown_step(None, opts.verbose);
                // The guest boots again in its natural orientation, and logs a rotation only
                // when it next makes one.
                if let Some(display) = &inst.display {
                    display.set_rotation(sim_core::rotation::Rotation::Deg0);
                }
                inst.booted.store(false, Ordering::Release);
                cfg = inst.x86_config(opts, launched, cpu)?;
                fold::announce_at_boot(&mut cfg.on_guest_event, fold);
            }
            emu_vmm::StopReason::Fault(msg) => {
                eprintln!("emu: guest fault: {}", fault_text(msg, cpu, named.as_deref()));
                return Ok(1);
            }
            _ => {
                emu_vmm::teardown_step(Some(crate::EXITING), opts.verbose);
                // `-quit-after-boot`'s code when it stopped it, else 130 or 143 when a signal did.
                return Ok(crate::quit_after_boot::code().unwrap_or_else(crate::on_signal::stopped_code));
            }
        }
    }
}

/// `-accel-check` on x86_64 Linux: usable when KVM or simee's own CPU is, with what runs the guest with `-accel`, as stock
/// prints its accelerator.
pub fn accel_check(accel: Option<bool>) -> (bool, String) {
    match pick_here(accel) {
        Ok(Pick::Kvm) => (true, KVM_USABLE.into()),
        Ok(Pick::Soft(engine, why)) => (true, soft_usable(engine, &why)),
        Err(why) => (false, why),
    }
}

/// [`accel_check`]'s line for KVM.
const KVM_USABLE: &str = "KVM is usable; simee's own x86 board runs the guest";

/// [`accel_check`]'s line for simee's own CPU.
fn soft_usable(engine: Engine, why: &WhySoft) -> String {
    let why = if *why == WhySoft::Named { format!("{CPU_VAR}={}", soft_name(engine)) } else { format!("no hardware acceleration: {why}") };
    format!("simee's own x86-64 CPU runs the guest on simee's own x86 board, without KVM ({why})")
}

/// Whether this process can run guests on KVM: `/dev/kvm` opens, has what the board needs, and makes
/// a VM (which fails with EBUSY while another hypervisor holds VT-x on kernels before 6.12). The
/// error says why not and how to fix it.
fn kvm_device() -> std::result::Result<(), String> {
    emu_kvm::open().and_then(|k| k.create_vm(0)).map(drop).map_err(|e| kvm_problem(&e))
}

/// `e` with its fix: [`emu_kvm::open`]'s errors carry theirs, a busy KVM's is added here.
fn kvm_problem(e: &emu_kvm::Error) -> String {
    match e {
        emu_kvm::Error::Kvm { err, .. } if err.kind() == std::io::ErrorKind::ResourceBusy => {
            format!("KVM is busy ({e}): stop the other hypervisor on this host (VirtualBox or VMware, say), or run Linux 6.12 or newer")
        }
        _ => e.to_string(),
    }
}

pub fn boot(
    env: &emu_avd::Env,
    name: &str,
    opts: &args::Opts,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: std::time::Instant,
) -> Result<ExitCode> {
    refuse_qemu().map_err(anyhow::Error::msg)?;
    let mut avd = opts.load(env, name)?;
    // The display this boot gives the guest, in this process's copy of the config only.
    let display = crate::profile::for_boot(&avd, opts.profile.as_deref(), opts.no_window);
    crate::profile::apply(&mut avd, &display);
    eprintln!("{}", display.banner());
    // Before anything is created or started, as on a Mac: refusing takes milliseconds.
    if !instance::allow_old_images()
        && let Some(why) = instance::unsupported(&avd)
    {
        anyhow::bail!(why);
    }
    instance::refuse_without_renderer(&avd, opts)?;
    if let Some(mb) = opts.code_cache_mb {
        set_code_cache_mb(mb).context("-code-cache-mb")?;
    }
    let pick = pick_here(opts.accel).and_then(|pick| for_image(avd.api_level(), pick));
    start_on(pick, |cpu| start(&avd, opts, cpu, signals, launched))
}

/// Everything of a boot that starts or creates something, once it is known that `cpu` can run the guest.
fn start(
    avd: &emu_avd::Avd,
    opts: &args::Opts,
    cpu: Cpu,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: std::time::Instant,
) -> Result<ExitCode> {
    opts.warn_ignored();
    if opts.shell {
        // The console's output is shown; the board's serial port isn't fed from stdin yet.
        eprintln!("emu: -shell: on x86_64 Linux the guest console is shown, but stdin isn't sent to it");
    }

    let stop = Arc::new(AtomicBool::new(false));
    // A foldable, once there is one: it resets a size it forced before the guest stops.
    let foldable: Arc<std::sync::OnceLock<Arc<fold::Foldable>>> = Arc::default();
    let held = Arc::new(crate::Held::default());
    crate::limit_stops(&held, opts.verbose, move |fault| fault_text(fault, cpu, std::env::var(BOARD_VAR).ok().as_deref()));
    {
        let stop = stop.clone();
        let foldable = foldable.clone();
        let held = held.clone();
        std::thread::Builder::new().name("stop-watch".into()).spawn(move || {
            // The machine's own steps have limits too (`limit_stops`). A second signal exits at once, except while a
            // foldable's forced size is reset (4 s at most).
            let limit = std::time::Duration::from_secs(15);
            let stopping = || {
                if let Some(f) = foldable.get() {
                    f.release();
                }
                emu_vmm::request_stop(&stop);
            };
            let Some((sig, forced)) = crate::on_signal::watch(&signals, limit, stopping, emu_vmm::writing_disks) else { return };
            match forced {
                crate::on_signal::Forced::Second(_) => eprintln!("emu: a second signal: exiting without finishing the shutdown"),
                crate::on_signal::Forced::Overrun => eprintln!("emu: shutdown took over 15 s; exiting"),
            }
            // As a hypervisor boot's (#967): logcat's tail drained (bounded), the advertisement
            // removed, then `_exit`.
            crate::exit_forced(crate::on_signal::exit_code(sig), &mut crate::Forced(&held));
        })?;
    }

    instance::ensure_adb_key();
    let inst = instance::Instance::prepare(avd, opts)?;
    inst.refuse_arm64_image()?;
    if let Some(spool) = &inst.logcat {
        let _ = held.logcat.set(spool.clone());
    }
    opts.camera_links(|k| avd.get(k).map(str::to_string))
        .into_iter()
        .for_each(|(f, s)| emu_vmm::pipe::camera::Cameras::global().link(f, s));
    // While an adb server lists this instance the thread follows its device list with no timer
    // (#2722, #2814); once the server goes away or drops it, it re-announces every few seconds.
    let (console_port, adb_port) = (inst.console_port, inst.adb_port);
    let _ = std::thread::Builder::new().name("adb-announce".into()).spawn(move || {
        loop {
            crate::adb_announce_turn(
                || emu_vmm::pipe::adb::AdbService::follow_listing(console_port),
                || std::thread::sleep(crate::ADB_REANNOUNCE),
                || emu_vmm::pipe::adb::AdbService::announce_port(adb_port),
            );
        }
    });
    let fold = fold::for_avd(avd, inst.sensors.clone(), inst.display.clone(), console_port).map(Arc::new);
    if let Some(f) = &fold {
        let _ = foldable.set(f.clone());
    }
    console::serve(
        inst.console_port,
        console::ConsoleInfo {
            avd_name: avd.name.clone(),
            instance_id: inst.instance_id.clone(),
            stop: stop.clone(),
            display: inst.display.clone(),
            inputs: inst.inputs.clone(),
            pointer: Default::default(),
            sensors: inst.sensors.clone(),
            clipboard: inst.clipboard.clone(),
            fingerprint: inst.fingerprint.clone(),
            gps: inst.gps.clone(),
            battery: inst.battery.clone(),
            telephony: inst.telephony.clone(),
            xr: inst.xr.clone(),
            car: inst.car.clone(),
            network: inst.network.clone(),
            nat_flows: inst.nat_flows.clone(),
            redirects: inst.redirects.clone(),
            audio: inst.audio_tap.clone(),
            audio_tee: crate::console::audio_tee(&avd.dir, &inst.audio_tap),
            mic: std::sync::Arc::new(emu_vmm::audio::mic::Mic::new(inst.audio_inject.clone())),
            ble: inst.ble.clone(),
            fold: fold.clone(),
            // Always `None` here (the x86 board has no balloon): `memory` reports the host's side,
            // and `memory target` says there is no balloon device.
            balloon: inst.balloon.clone(),
            guest_ram_bytes: inst.plan(opts).ram_bytes,
            software_mode: true,
            rotation_unknown: instance::rotation_unknown(avd),
            // The board binds its vCPUs to both on KVM. Those of simee's own CPU follow no clock and can't be
            // sampled yet, so `clock` and `profile start` say so there.
            clock: inst.clock.clone(),
            profiler: inst.profiler.clone(),
            disk_waits: inst.disk_waits.clone(),
            profile_dir: emu_avd::private::private_state_dir(&avd.dir).ok(),
        },
    )?;
    // `-report-console`: the bound port to the script that asked, before the guest starts.
    if let Some(spec) = &opts.report_console {
        crate::report_console::report(spec, inst.console_port).map_err(anyhow::Error::msg)?;
    }
    // The stop watcher holds `held` for the life of the process: an early return removes the
    // advertisement through the guard.
    let _advert_guard = crate::AdvertGuard(&held);
    let grpc_lines = crate::start_grpc(&inst, opts);
    *held.advert.lock().unwrap_or_else(|e| e.into_inner()) =
        console::Advertisement::write(&avd.name, &avd.dir, inst.console_port, inst.adb_port, inst.instance_id.as_deref(), &grpc_lines);
    let display = inst.display.clone().and_then(|d| display_server::start(&avd.dir, d, inst.inputs.clone(), stop.clone()));
    // On stdout: launchers watch for the first line and the `emulator-<port>` serial.
    println!("emu: {} on emulator-{} (adb port {adb_port})", avd.name, inst.console_port);
    let code = run_own(&inst, opts, cpu, launched, &stop, fold.as_ref())?;
    crate::exit_after_stop(code, &mut crate::Shutdown { inst: &inst, held: &held, avd_dir: &avd.dir, display, verbose: opts.verbose })
}

/// The libraries (or library versions) `library` links that this host doesn't have, as glibc's
/// `ldd` names them. Empty when it all resolves, and when `ldd` can't say: the driver is tried then.
pub fn missing_libraries(library: &std::path::Path) -> Vec<String> {
    let out = std::process::Command::new("ldd").arg(library).env("LC_ALL", "C").stdin(std::process::Stdio::null()).output();
    out.map(|o| unresolved(&format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))).unwrap_or_default()
}

/// What `ldd` prints as not found: `libX.so.1 => not found`, or ``version `GLIBC_2.38' not found``.
fn unresolved(ldd: &str) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for line in ldd.lines().filter(|l| l.contains("not found")) {
        let name = match line.split_once("version `").and_then(|(_, rest)| rest.split_once('\'')) {
            Some((version, _)) => version,
            None => line.split_whitespace().next().unwrap_or_default(),
        };
        if !name.is_empty() && !missing.iter().any(|m| m == name) {
            missing.push(name.to_owned());
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ldd_names_the_missing_libraries_and_versions_once() {
        let ldd = "\tlinux-vdso.so.1 (0x00007ffd)\n\tlibxshmfence.so.1 => not found\n\tlibc.so.6 => /lib/libc.so.6 (0x00007f)\n\
                   /l/libvulkan_lvp.so: /lib/libc.so.6: version `GLIBC_2.38' not found (required by /l/libvulkan_lvp.so)\n\
                   \tlibxshmfence.so.1 => not found\n";
        assert_eq!(unresolved(ldd), ["libxshmfence.so.1", "GLIBC_2.38"]);
        assert!(unresolved("\tstatically linked\n").is_empty());
        assert!(missing_libraries(&std::env::current_exe().expect("exe")).is_empty(), "this test runs, so its libraries are here");
    }

    #[test]
    fn a_setting_that_asked_for_qemu_ends_the_start() {
        for (board, qemu, set, unset) in [
            (Some("qemu"), None, "EMU_X86_BOARD=qemu: ", "Unset EMU_X86_BOARD:"),
            (Some(" qemu "), Some(""), "EMU_X86_BOARD=qemu: ", "Unset EMU_X86_BOARD:"),
            (Some("qemu"), Some("/opt/q"), "EMU_X86_BOARD=qemu: ", "Unset EMU_X86_BOARD:"),
            (None, Some("/opt/q"), "EMU_QEMU=/opt/q: ", "Unset EMU_QEMU:"),
            // Even where the board named is one that is there.
            (Some("native"), Some("/opt/a=b"), "EMU_QEMU=/opt/a=b: ", "Unset EMU_QEMU:"),
        ] {
            let why = no_qemu(board, qemu).expect_err("refused");
            assert!(why.starts_with(set) && why.contains(unset) && why.contains("v0.6.0 was the last release"), "{why}");
            let mut started = false;
            let got = start_on(no_qemu(board, qemu).map(|()| Pick::Kvm), |_| {
                started = true;
                Ok(())
            });
            assert_eq!((got.expect_err("refused").to_string(), started), (why, false));
        }
        for (board, qemu) in [(None, None), (Some(""), Some("")), (Some("native"), None)] {
            assert_eq!(no_qemu(board, qemu), Ok(()), "{board:?} {qemu:?}");
        }
    }

    /// A host's CPU without what a guest is offered.
    fn lacking() -> SoftError {
        SoftError::Lacks("SSE4_1, SSE4_2".into())
    }

    /// A system that lets nobody run code from a memory file.
    fn no_code() -> SoftError {
        SoftError::NoCode(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    }

    /// [`pick_cpu`] without [`CPU_VAR`], on a host with KVM or without, and with simee's own CPU or without.
    fn pick(native: bool, accel: Option<bool>, kvm: bool, own: bool) -> std::result::Result<Pick, String> {
        let kvm = || if kvm { Ok(()) } else { Err("no /dev/kvm".to_owned()) };
        pick_cpu(native, None, accel, kvm, || if own { Ok(()) } else { Err(lacking()) })
    }

    fn no_kvm() -> WhySoft {
        WhySoft::NoKvm("no /dev/kvm".into())
    }

    #[test]
    fn kvm_runs_the_guest_and_simees_own_cpu_without_it_and_a_named_board_never_falls_back() {
        for (var, native) in [(None, false), (Some(""), false), (Some(" native "), true)] {
            assert_eq!(native_named(var), Ok(native), "{var:?}");
        }
        assert_eq!(native_named(Some("kvm")), Err("EMU_X86_BOARD=kvm: use native, or unset it".into()));
        let soft = |why| Ok(Pick::Soft(Engine::Translate, why));
        for (native, accel, with_kvm, without) in [
            (false, None, Ok(Pick::Kvm), soft(no_kvm())),
            (false, Some(true), Ok(Pick::Kvm), Err("-accel on: no /dev/kvm")),
            (false, Some(false), soft(WhySoft::AccelOff), soft(WhySoft::AccelOff)),
            (true, None, Ok(Pick::Kvm), Err("EMU_X86_BOARD=native: no /dev/kvm")),
            (true, Some(true), Ok(Pick::Kvm), Err("EMU_X86_BOARD=native: no /dev/kvm")),
        ] {
            assert_eq!(pick(native, accel, true, true), with_kvm.map_err(str::to_owned), "{native} {accel:?} with KVM");
            assert_eq!(pick(native, accel, false, true), without.map_err(str::to_owned), "{native} {accel:?} without");
        }
        let why = pick(true, Some(false), true, true).expect_err("no KVM asked");
        assert!(why.contains("drop -accel off") && why.contains("simee's own CPU"), "{why}");
    }

    #[test]
    fn api_29_is_refused_on_simees_own_cpu_unless_that_is_named() {
        let soft = |why| Pick::Soft(Engine::Translate, why);
        for why in [no_kvm(), WhySoft::AccelOff] {
            let said = for_image(Some(29), soft(why.clone())).expect_err("it never boots");
            assert!(said.starts_with("API 29 ") && said.contains("EMU_X86_CPU=soft") && said.contains(&why.to_string()), "{said}");
            for api in [Some(30), Some(33), Some(36), None] {
                assert_eq!(for_image(api, soft(why.clone())), Ok(soft(why.clone())), "{api:?}");
            }
        }
        for pick in [Pick::Kvm, soft(WhySoft::Named), Pick::Soft(Engine::Interpret, WhySoft::Named)] {
            assert_eq!(for_image(Some(29), pick.clone()), Ok(pick));
        }
    }

    #[test]
    fn a_host_that_can_run_neither_gets_an_error_and_never_the_interpreter() {
        assert_eq!(pick(false, None, false, false), Err(cannot_run(&no_kvm(), &lacking())));
        assert_eq!(pick(false, Some(false), true, false), Err(cannot_run(&WhySoft::AccelOff, &lacking())), "KVM is turned off");
        assert_eq!(pick(false, None, true, false), Ok(Pick::Kvm), "KVM needs nothing of simee's own CPU");
        for kvm in [true, false] {
            for own in [true, false] {
                for accel in [None, Some(false), Some(true)] {
                    let got = pick(false, accel, kvm, own);
                    let runs = if accel == Some(false) { own } else { kvm || (own && accel.is_none()) };
                    assert_eq!(got.is_ok(), runs, "{accel:?} {kvm} {own}: {got:?}");
                    assert!(!matches!(got, Ok(Pick::Soft(Engine::Interpret, _))), "{accel:?} {kvm} {own}");
                }
            }
        }
    }

    /// What the user reads where neither can run the guest, and that nothing was started.
    #[test]
    fn a_boot_that_nothing_can_run_ends_with_both_reasons_and_their_fixes_before_it_starts() {
        let denied = "/dev/kvm exists but this user can't open it. Add yourself to the `kvm` group.";
        let boot = |accel, own: fn() -> SoftError| {
            let mut started = false;
            let picked = pick_cpu(false, None, accel, || Err(denied.to_owned()), || Err(own()));
            let got = start_on(picked, |_| {
                started = true;
                Ok(())
            });
            assert!(!started, "something was started");
            got.expect_err("nothing can run the guest").to_string()
        };
        let cpu: [&str; 4] = ["SSE4_1, SSE4_2", "this host's CPU lacks", "`kvm64`", "`x86-64-v2-AES`"];
        let memory: [&str; 4] = ["memfd", "vm.memfd_noexec", "root", "container"];
        for (own, reasons, others) in [(lacking as fn() -> SoftError, cpu, memory), (no_code, memory, cpu)] {
            let (auto, off) = (boot(None, own), boot(Some(false), own));
            assert!(auto.contains(denied.trim_end_matches('.')), "{auto}");
            assert!(off.contains("-accel off turns it off") && !off.contains("/dev/kvm"), "{off}");
            for why in [auto, off] {
                for want in reasons.iter().chain(&["v0.6.0 was the last release"]) {
                    assert!(why.contains(want), "{want} missing from: {why}");
                }
                assert!(!others.iter().any(|other| why.contains(other)), "{why}");
                assert!(!why.contains("interpreter"), "no Android boot was tried on it: {why}");
                assert!(!why.contains('\n') && !why.contains(".."), "{why}");
            }
        }
        let mut ran = None;
        start_on(Ok(Pick::Soft(Engine::Translate, no_kvm())), |cpu| {
            ran = Some(cpu);
            Ok(())
        })
        .expect("starts");
        assert_eq!(ran, Some(Cpu::Soft(Engine::Translate)));
    }

    #[test]
    fn simees_own_cpu_asked_for_by_name_never_looks_for_kvm() {
        for engine in [Engine::Translate, Engine::Interpret] {
            let pick = |native, accel, own: bool| {
                let own = || if own { Ok(()) } else { Err(lacking()) };
                pick_cpu(native, Some(Cpu::Soft(engine)), accel, || panic!("KVM was looked for"), own)
            };
            for native in [false, true] {
                for accel in [None, Some(false)] {
                    assert_eq!(pick(native, accel, true), Ok(Pick::Soft(engine, WhySoft::Named)), "{native} {accel:?}");
                    // Before the boot has started anything, and without a fallback.
                    let got = pick(native, accel, false);
                    match engine {
                        Engine::Translate => {
                            let why = got.expect_err("can't run");
                            assert!(why.starts_with("EMU_X86_CPU=soft: ") && why.contains(&no_own_cpu(&lacking())), "{why}");
                        }
                        Engine::Interpret => assert_eq!(got, Ok(Pick::Soft(engine, WhySoft::Named)), "{native} {accel:?}"),
                    }
                }
                let why = pick(native, Some(true), true).expect_err("KVM or nothing");
                assert!(why.contains("-accel on") && why.contains(&format!("EMU_X86_CPU={}", soft_name(engine))), "{why}");
            }
        }
    }

    #[test]
    fn kvm_asked_for_by_name_never_turns_into_simees_own_cpu() {
        let pick = |native, accel, kvm: bool| {
            let kvm = || if kvm { Ok(()) } else { Err("no /dev/kvm".to_owned()) };
            pick_cpu(native, Some(Cpu::Kvm), accel, kvm, || panic!("simee's own CPU was looked at"))
        };
        for native in [false, true] {
            for accel in [None, Some(true)] {
                assert_eq!(pick(native, accel, true), Ok(Pick::Kvm), "{native} {accel:?}");
                assert_eq!(pick(native, accel, false), Err("EMU_X86_CPU=kvm: no /dev/kvm".into()), "{native} {accel:?}");
            }
            assert!(pick(native, Some(false), true).expect_err("both").contains("-accel off"));
        }
    }

    #[test]
    fn this_host_runs_simees_own_cpu() {
        // Every x86-64 machine that tests simee has what it needs.
        assert_eq!(emu_vmm::hv::x86::soft_usable().map_err(|e| e.to_string()), Ok(()));
        // (Unless the environment names another board or CPU.)
        if [BOARD_VAR, CPU_VAR, QEMU_VAR].iter().all(|var| std::env::var_os(var).is_none()) {
            assert_eq!(x86_board(Some(false), None), Ok(instance::X86Board::Soft));
        }
    }

    #[test]
    fn the_log_names_the_cpu_that_runs_the_guest() {
        // scripts/ and the workflows look for these.
        assert!(own_board_line(Cpu::Kvm).contains("guest CPU on KVM"));
        for engine in [Engine::Translate, Engine::Interpret] {
            let line = own_board_line(Cpu::Soft(engine));
            assert!(line.contains("guest CPU is simee's own x86-64 CPU") && !line.contains("on KVM"), "{line}");
            assert_eq!(line.contains("interpreted"), engine == Engine::Interpret);
            assert!(soft_usable(engine, &WhySoft::Named).contains(&format!("EMU_X86_CPU={}", soft_name(engine))));
        }
        let line = soft_usable(Engine::Translate, &no_kvm());
        assert!(line.contains("without KVM (") && line.contains("no hardware acceleration: no /dev/kvm"), "{line}");
    }

    #[test]
    fn only_a_fault_of_kvms_on_kvm_is_told_the_way_around_it() {
        for fault in ["vcpu0: entry failed (reason 0x80000021, cpu 3) (rip 0x0)", "vcpu0: KVM internal error 1"] {
            assert_eq!(fault_text(fault.into(), Cpu::Kvm, None), without_kvm_hint(fault, None));
            assert_eq!(fault_text(fault.into(), Cpu::Kvm, Some("native")), without_kvm_hint(fault, Some("native")));
            for engine in [Engine::Translate, Engine::Interpret] {
                assert_eq!(fault_text(fault.into(), Cpu::Soft(engine), None), fault, "KVM ran nothing");
            }
        }
        for cpu in [Cpu::Kvm, Cpu::Soft(Engine::Translate)] {
            assert_eq!(fault_text("vcpu0: triple fault (rip 0x0)".into(), cpu, None), "vcpu0: triple fault (rip 0x0)");
        }
    }

    #[test]
    fn a_failure_of_kvms_own_names_the_way_around_it_and_no_other_does() {
        let kvm = || emu_kvm::Error::Kvm { call: "KVM_CREATE_VCPU", err: std::io::Error::other("no") };
        assert!(is_kvms(&kvm().into()));
        assert!(is_kvms(&anyhow::Error::new(kvm()).context("creating vCPU 0")));
        assert!(is_kvms(&anyhow::anyhow!("this host's KVM allows 4 vCPUs per VM; the machine asks for 8")));
        assert!(!is_kvms(&anyhow::anyhow!("no such file").context("opening /avd/KVM/system.img")));
        assert!(is_kvms_fault("vcpu0: entry failed (reason 0x80000021, cpu 3) (rip 0x0)"));
        assert!(is_kvms_fault("vcpu0: KVM internal error 1: it couldn't emulate an instruction"));
        assert!(!is_kvms_fault("vcpu0: triple fault (rip 0x0)"));
        assert_eq!(without_kvm_hint("it broke.", None), "it broke; -accel off runs the guest on simee's own CPU, without KVM");
        // `-accel off` is refused beside EMU_X86_BOARD=native.
        assert_eq!(
            without_kvm_hint("it broke", Some("native")),
            "it broke; -accel off, with EMU_X86_BOARD unset, runs the guest on simee's own CPU, without KVM"
        );
    }

    #[test]
    fn a_busy_kvm_says_what_holds_it() {
        let busy = emu_kvm::Error::Kvm { call: "KVM_CREATE_VM", err: std::io::ErrorKind::ResourceBusy.into() };
        let line = kvm_problem(&busy);
        assert!(line.contains("KVM_CREATE_VM") && line.contains("stop the other hypervisor"), "{line}");
        let other = emu_kvm::Error::Unsupported("irqfd");
        assert_eq!(kvm_problem(&other), other.to_string());
    }
}
