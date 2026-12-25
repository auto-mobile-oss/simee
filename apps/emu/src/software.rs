//! Software mode (#55): booting an x86_64 AVD on a Linux host. Where `/dev/kvm` is usable the guest
//! runs on simee's own x86 board, in this process (`emu_vmm::x86::android`, #4791). Without KVM (and
//! with `-accel off`) its CPU runs in QEMU's multi-threaded TCG on stock's x86 board, and emu serves
//! everything else (`emu_vmm::soft`). The console port, `display.sock` and adb work as on a Mac.
//!
//! `EMU_X86_BOARD=native` or `qemu` names the board; `qemu` on KVM is kept for one release (#4826).
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use emu_vmm::soft::Accel;

use crate::{args, console, display_server, instance};

/// Names the board, `native` or `qemu`; unset, KVM decides.
const BOARD_VAR: &str = "EMU_X86_BOARD";

/// What runs the guest: simee's own x86 board on KVM, or QEMU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Native,
    Qemu,
}

/// The board that [`BOARD_VAR`]'s value `var` names, if it names one.
fn named_board(var: Option<&str>) -> std::result::Result<Option<Kind>, String> {
    match var.map(str::trim) {
        None | Some("") => Ok(None),
        Some("native") => Ok(Some(Kind::Native)),
        Some("qemu") => Ok(Some(Kind::Qemu)),
        Some(other) => Err(format!("{BOARD_VAR}={other}: use native or qemu")),
    }
}

/// The board for `-accel` (`accel`: None is auto) and the one named: simee's own wherever KVM is
/// usable. One asked for by name never turns into the other, and `-accel on` never into TCG.
fn pick_board(
    named: Option<Kind>,
    accel: Option<bool>,
    kvm: impl FnOnce() -> std::result::Result<(), String>,
) -> std::result::Result<Kind, String> {
    match (named, accel) {
        (Some(Kind::Native), Some(false)) => {
            Err(format!("{BOARD_VAR}=native runs on KVM alone; drop -accel off, or unset {BOARD_VAR} to use QEMU's TCG"))
        }
        (Some(Kind::Native), _) => kvm().map(|()| Kind::Native).map_err(|why| format!("{BOARD_VAR}=native: {why}")),
        (Some(Kind::Qemu), _) | (None, Some(false)) => Ok(Kind::Qemu),
        (None, Some(true)) => kvm().map(|()| Kind::Native).map_err(|why| format!("-accel on: {why}")),
        (None, None) => Ok(if kvm().is_ok() { Kind::Native } else { Kind::Qemu }),
    }
}

/// [`pick_board`] for this host and environment.
fn board_kind(accel: Option<bool>) -> std::result::Result<Kind, String> {
    pick_board(named_board(std::env::var(BOARD_VAR).ok().as_deref())?, accel, kvm_device)
}

/// Whether guests here run in QEMU, so that provisioning has to fetch one.
pub fn needs_qemu(accel: Option<bool>) -> bool {
    board_kind(accel) != Ok(Kind::Native)
}

/// What runs the guest, ready to start.
enum Board {
    Qemu(std::path::PathBuf, Accel),
    Native,
}

fn board(opts: &args::Opts) -> Result<Board> {
    if board_kind(opts.accel).map_err(anyhow::Error::msg)? == Kind::Native {
        if opts.verbose {
            eprintln!("emu: guest CPU on KVM, on simee's own x86 board");
        }
        return Ok(Board::Native);
    }
    let qemu = find_qemu().context(NEED_QEMU)?;
    let (major, minor) = emu_vmm::soft::check_qemu(&qemu)?;
    let (accel, why_tcg) = pick_accel(opts.accel, if opts.accel == Some(false) { Ok(()) } else { kvm(&qemu) })?;
    if opts.verbose {
        let on = match (accel, why_tcg) {
            (Accel::Kvm, _) => "KVM".to_string(),
            (Accel::Tcg, why) => format!("TCG ({})", why.unwrap_or_default()),
        };
        eprintln!("emu: software mode: QEMU {major}.{minor} at {}, guest CPU on {on}", qemu.display());
    }
    Ok(Board::Qemu(qemu, accel))
}

/// Runs the guest on the native board until it powers off, faults or is stopped, booting it again
/// when it resets; the exit code.
fn run_native(inst: &instance::Instance, opts: &args::Opts, launched: std::time::Instant, stop: &Arc<AtomicBool>) -> Result<i32> {
    let mut cfg = inst.machine_config(opts, launched)?;
    // Beside kernel load and VM setup, and once: a guest reboot finds the renderer up. Nothing
    // fallible runs between here and `run`, which claims it.
    inst.start_native_renderer(opts)?;
    loop {
        let out = emu_vmm::x86::android::run(cfg, stop.clone())?;
        if opts.verbose {
            crate::print_stopped(&out, inst.logcat.as_ref());
        }
        match out.reason {
            emu_vmm::StopReason::Reset if !stop.load(Ordering::SeqCst) => {
                emu_vmm::teardown_step(None, opts.verbose);
                cfg = inst.machine_config(opts, launched)?;
            }
            emu_vmm::StopReason::Fault(msg) => {
                eprintln!("emu: guest fault: {msg}");
                return Ok(1);
            }
            _ => {
                emu_vmm::teardown_step(Some(crate::EXITING), opts.verbose);
                return Ok(crate::on_signal::stopped_code());
            }
        }
    }
}

/// What to tell someone without a usable QEMU.
const NEED_QEMU: &str = "without a usable /dev/kvm the guest's CPU runs in QEMU 11.1 or newer, which distro packages don't ship: build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh); scripts/qemu-deps.sh checks the host first, and on Debian/Ubuntu the build needs: apt-get install -y build-essential ninja-build pkg-config python3-venv python3-tomli libglib2.0-dev libpixman-1-dev libslirp-dev xz-utils), or fetch a prebuilt, patched one with `emu -provision 36` (SHA-256 checked, installed beside the SDK; needs glibc 2.35 or newer), or point EMU_QEMU at a qemu-system-x86_64 that is 11.1 or newer (docs/install.md, \"Linux: Android in software mode\")";

/// The QEMU to run: `EMU_QEMU`, else the one on `PATH` when it is new enough, else the prebuilt
/// one `emu -provision` installed under the SDK (`emu_sdk::qemu`), else whatever is on `PATH`
/// (so the error says how old it is).
pub fn find_qemu() -> Option<std::path::PathBuf> {
    let env_qemu = std::env::var("EMU_QEMU").ok();
    let path = std::env::var("PATH").unwrap_or_default();
    let installed = || {
        let q = emu_sdk::qemu::installed(emu_avd::Env::from_env().sdk_or_default().as_path())?;
        // A prebuilt binary this host can't load is no QEMU: say why, and fall to the build hint.
        match emu_sdk::qemu::host_glibc_verdict() {
            Ok(()) => Some(q),
            Err(why) => {
                eprintln!("emu: not using {}: {why}", q.display());
                None
            }
        }
    };
    choose_qemu(emu_vmm::soft::find_qemu(env_qemu.as_deref(), &path), env_qemu.is_some_and(|q| !q.is_empty()), installed, |q| {
        emu_vmm::soft::check_qemu(q).is_ok()
    })
}

/// [`find_qemu`]'s choice: `found` (`EMU_QEMU` or `PATH`; `explicit` when it is `EMU_QEMU`, which
/// is never second-guessed) wins when it passes `usable`, then `installed`, then `found` again.
fn choose_qemu(
    found: Option<std::path::PathBuf>,
    explicit: bool,
    installed: impl FnOnce() -> Option<std::path::PathBuf>,
    usable: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    match found {
        Some(q) if explicit || usable(&q) => Some(q),
        other => installed().or(other),
    }
}

/// `-accel-check` on x86_64 Linux: usable when KVM is, or a new enough QEMU is there, with what
/// runs the guest, as stock prints its accelerator.
pub fn accel_check() -> (bool, String) {
    match board_kind(None) {
        Ok(Kind::Native) => return (true, NATIVE_USABLE.into()),
        Ok(Kind::Qemu) => {}
        Err(why) => return (false, why),
    }
    let qemu = find_qemu()
        .ok_or_else(|| NEED_QEMU.to_string())
        .and_then(|q| emu_vmm::soft::check_qemu(&q).map(|v| (q, v)).map_err(|e| e.to_string()));
    let kvm = match &qemu {
        Ok((q, _)) => kvm(q),
        Err(_) => kvm_device(),
    };
    accel_line(qemu, kvm)
}

/// [`accel_check`]'s line for the native board.
const NATIVE_USABLE: &str = "KVM is usable; simee's own x86 board runs the guest, without QEMU";

/// Whether this process can run guests on KVM: `/dev/kvm` opens, has what QEMU needs, and makes
/// a VM (which fails with EBUSY while another hypervisor holds VT-x on kernels before 6.12). The
/// error says why not and how to fix it.
fn kvm_device() -> std::result::Result<(), String> {
    emu_kvm::open().and_then(|k| k.create_vm(0)).map(drop).map_err(|e| e.to_string())
}

/// [`kvm_device`], and `qemu` was built with KVM (`-accel help` lists it).
fn kvm(qemu: &std::path::Path) -> std::result::Result<(), String> {
    kvm_device()?;
    let out = std::process::Command::new(qemu).args(["-accel", "help"]).output().map_err(|e| format!("running {}: {e}", qemu.display()))?;
    if lists_kvm(&String::from_utf8_lossy(&out.stdout)) {
        Ok(())
    } else {
        Err(format!("{} was built without KVM (its -accel help doesn't list kvm)", qemu.display()))
    }
}

/// Whether QEMU's `-accel help` output names KVM.
fn lists_kvm(help: &str) -> bool {
    help.lines().skip(1).any(|l| l.trim() == "kvm")
}

/// [`accel_check`]'s verdict from what it found.
fn accel_line(qemu: std::result::Result<(std::path::PathBuf, (u32, u32)), String>, kvm: std::result::Result<(), String>) -> (bool, String) {
    match qemu {
        Ok((path, (major, minor))) => (
            true,
            match kvm {
                Ok(()) => format!("software mode: QEMU {major}.{minor} on KVM at {} with emu's devices", path.display()),
                Err(why) => format!(
                    "software mode: QEMU {major}.{minor} TCG at {} with emu's devices (no hardware acceleration: {why})",
                    path.display()
                ),
            },
        ),
        Err(why) => (false, why),
    }
}

/// What runs the guest for `-accel` (`want`: None is auto) given whether KVM is usable: KVM when
/// it is and isn't turned off, TCG otherwise; `-accel on` without KVM is an error.
fn pick_accel(want: Option<bool>, kvm: std::result::Result<(), String>) -> Result<(Accel, Option<String>)> {
    match (want, kvm) {
        (Some(false), _) => Ok((Accel::Tcg, Some("-accel off".into()))),
        (_, Ok(())) => Ok((Accel::Kvm, None)),
        (None, Err(why)) => Ok((Accel::Tcg, Some(why))),
        (Some(true), Err(why)) => anyhow::bail!("-accel on: {why}"),
    }
}

pub fn boot(
    env: &emu_avd::Env,
    name: &str,
    opts: &args::Opts,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: std::time::Instant,
) -> Result<ExitCode> {
    let mut avd = env.load(name)?;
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
    if opts.net_segment.is_some() {
        anyhow::bail!("-net-segment isn't available in software mode yet (a second NIC would need QEMU's vhost-user net; #539)");
    }
    crate::quit_after_boot::in_software_mode(opts.quit_after_boot.is_some(), opts.strict_flags).map_err(anyhow::Error::msg)?;
    let board = board(opts)?;
    opts.warn_ignored();
    if opts.shell {
        // The console's output is shown; neither board's serial port is fed from stdin yet.
        eprintln!("emu: -shell: software mode shows the guest console but doesn't send it stdin");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let held = Arc::new(crate::Held::default());
    {
        let stop = stop.clone();
        let held = held.clone();
        std::thread::Builder::new().name("stop-watch".into()).spawn(move || {
            // QEMU gets 10 s to quit (`emu_vmm::soft`); don't outlive that by much, and a second
            // signal exits at once.
            let limit = std::time::Duration::from_secs(15);
            let Some((sig, forced)) = crate::on_signal::watch(&signals, limit, || emu_vmm::request_stop(&stop)) else { return };
            match forced {
                crate::on_signal::Forced::Second(_) => eprintln!("emu: a second signal: exiting without finishing the shutdown"),
                crate::on_signal::Forced::Overrun => eprintln!("emu: shutdown took over 15 s; exiting"),
            }
            // As a hypervisor boot's (#967): logcat's tail drained (bounded), the advertisement
            // removed, then `_exit`.
            crate::exit_forced(crate::on_signal::exit_code(sig), &mut crate::Forced(&held));
        })?;
    }

    let inst = instance::Instance::prepare(&avd, opts)?;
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
    console::serve(
        inst.console_port,
        console::ConsoleInfo {
            avd_name: avd.name.clone(),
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
            // Foldable postures aren't wired in software mode yet.
            fold: None,
            // Always `None` here (software mode has no balloon): `memory` reports the host's side,
            // and `memory target` says software mode has no balloon device.
            balloon: inst.balloon.clone(),
            guest_ram_bytes: inst.plan(opts).ram_bytes,
            software_mode: true,
            rotation_unknown: instance::rotation_unknown(&avd),
            // The native board binds its vCPUs to both. QEMU keeps its own clock and its vCPUs can't be
            // sampled, so `clock` and `profile start` say there.
            clock: if matches!(board, Board::Native) { inst.clock.clone() } else { Default::default() },
            profiler: if matches!(board, Board::Native) { inst.profiler.clone() } else { Default::default() },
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
    let grpc_lines = match board {
        Board::Native => crate::start_grpc(&inst, opts),
        Board::Qemu(..) => {
            // No sound device there, so audio calls would hang or record nothing.
            let asked = crate::grpc::wanted(opts.grpc, std::env::var(crate::grpc::GRPC_VAR).ok().as_deref());
            if !matches!(asked, Ok(None)) {
                eprintln!("emu: gRPC not started: the QEMU board doesn't have it; {BOARD_VAR}=native does");
            }
            String::new()
        }
    };
    *held.advert.lock().unwrap_or_else(|e| e.into_inner()) =
        console::Advertisement::write(&avd.name, &avd.dir, inst.console_port, inst.adb_port, inst.instance_id.as_deref(), &grpc_lines);
    let display = inst.display.clone().and_then(|d| display_server::start(&avd.dir, d, inst.inputs.clone(), stop.clone()));
    // On stdout: launchers watch for the first line and the `emulator-<port>` serial.
    println!("emu: {} on emulator-{} (adb port {adb_port})", avd.name, inst.console_port);
    let code = match board {
        Board::Native => run_native(&inst, opts, launched, &stop)?,
        Board::Qemu(qemu, accel) => match emu_vmm::soft::run(inst.soft_config(opts, qemu, accel, held.qemu_pid.clone())?, stop)? {
            // 130 or 143 when a signal stopped it.
            emu_vmm::soft::Exit::PowerOff | emu_vmm::soft::Exit::Stopped => crate::on_signal::stopped_code(),
            emu_vmm::soft::Exit::Failed(why) => {
                eprintln!("emu: {why}");
                1
            }
        },
    };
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
    fn accel_check_says_what_runs_the_guest_or_what_is_missing() {
        let found = Ok((std::path::PathBuf::from("/q/qemu-system-x86_64"), (11, 1)));
        let (ok, line) = accel_line(found.clone(), Err("/dev/kvm doesn't exist".into()));
        assert!(ok);
        assert_eq!(
            line,
            "software mode: QEMU 11.1 TCG at /q/qemu-system-x86_64 with emu's devices (no hardware acceleration: /dev/kvm doesn't exist)"
        );
        assert_eq!(accel_line(found, Ok(())), (true, "software mode: QEMU 11.1 on KVM at /q/qemu-system-x86_64 with emu's devices".into()));
        let (ok, line) = accel_line(Err(NEED_QEMU.to_string()), Ok(()));
        assert!(!ok && line.contains("QEMU 11.1 or newer"), "{line}");
    }

    #[test]
    fn kvm_picks_the_board_unless_one_is_named_and_a_named_one_never_falls_back() {
        use Kind::{Native, Qemu};
        for (var, named) in [(None, None), (Some(""), None), (Some("qemu"), Some(Qemu)), (Some(" native "), Some(Native))] {
            assert_eq!(named_board(var), Ok(named), "{var:?}");
        }
        assert_eq!(named_board(Some("kvm")), Err("EMU_X86_BOARD=kvm: use native or qemu".into()));
        let pick = |named, accel, kvm: bool| pick_board(named, accel, || if kvm { Ok(()) } else { Err("no /dev/kvm".into()) });
        for (named, accel, with_kvm, without) in [
            (None, None, Ok(Native), Ok(Qemu)),
            (None, Some(true), Ok(Native), Err("-accel on: no /dev/kvm")),
            (None, Some(false), Ok(Qemu), Ok(Qemu)),
            (Some(Qemu), None, Ok(Qemu), Ok(Qemu)),
            (Some(Qemu), Some(false), Ok(Qemu), Ok(Qemu)),
            (Some(Native), None, Ok(Native), Err("EMU_X86_BOARD=native: no /dev/kvm")),
            (Some(Native), Some(true), Ok(Native), Err("EMU_X86_BOARD=native: no /dev/kvm")),
        ] {
            assert_eq!(pick(named, accel, true), with_kvm.map_err(str::to_owned), "{named:?} {accel:?} with KVM");
            assert_eq!(pick(named, accel, false), without.map_err(str::to_owned), "{named:?} {accel:?} without");
        }
        let why = pick(Some(Native), Some(false), true).expect_err("no KVM asked");
        assert!(why.contains("drop -accel off"), "{why}");
    }

    #[test]
    fn the_installed_prebuilt_qemu_beats_an_old_one_on_path_but_never_env_qemu() {
        use std::path::PathBuf;
        let p = |s: &str| Some(PathBuf::from(s));
        let installed = || p("/sdk/simee/qemu/t/bin/qemu-system-x86_64");
        // an old PATH qemu loses to the installed one
        assert_eq!(choose_qemu(p("/usr/bin/q"), false, installed, |_| false), installed());
        // a new enough PATH qemu stays
        assert_eq!(choose_qemu(p("/usr/bin/q"), false, installed, |_| true), p("/usr/bin/q"));
        // EMU_QEMU is the user's word, old or not
        assert_eq!(choose_qemu(p("/opt/q"), true, installed, |_| false), p("/opt/q"));
        // nothing installed: the old one is reported as such
        assert_eq!(choose_qemu(p("/usr/bin/q"), false, || None, |_| false), p("/usr/bin/q"));
        assert_eq!(choose_qemu(None, false, || None, |_| true), None);
        assert_eq!(choose_qemu(None, false, installed, |_| true), installed());
    }

    #[test]
    fn a_missing_qemu_names_the_build_script_and_the_docs() {
        for want in [
            "emu -provision 36",
            "11.1 or newer",
            "scripts/qemu-build.sh",
            "scripts/qemu-deps.sh",
            "apt-get install -y",
            "ninja-build",
            "libslirp-dev",
            "EMU_QEMU",
            "docs/install.md",
        ] {
            assert!(NEED_QEMU.contains(want), "{want} missing from: {NEED_QEMU}");
        }
        assert!(!NEED_QEMU.contains("install it"), "distro packages are older than 11.1");
        let (ok, line) = accel_line(Err(NEED_QEMU.to_string()), Err("/dev/kvm doesn't exist".into()));
        assert!(!ok && line.contains("scripts/qemu-build.sh"), "{line}");
    }

    #[cfg(unix)]
    #[test]
    fn a_qemu_older_than_the_minimum_says_what_it_found() {
        let dir = std::env::temp_dir().join(format!("emu-old-qemu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let q = dir.join("qemu-system-x86_64");
        sim_core::script::write_script(&q, "echo 'QEMU emulator version 6.2.0 (Debian 1:6.2+dfsg)'\n");
        let err = emu_vmm::soft::check_qemu(&q).expect_err("6.2 is too old").to_string();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(err.contains("QEMU 6.2") && err.contains("11.1 or newer"), "{err}");
    }

    #[test]
    fn qemus_accelerator_list_says_whether_it_has_kvm() {
        assert!(lists_kvm("Accelerators supported in QEMU binary:\ntcg\nkvm\n"));
        assert!(!lists_kvm("Accelerators supported in QEMU binary:\ntcg\n"));
        assert!(!lists_kvm("kvm\n"), "the heading line isn't an accelerator");
    }

    #[test]
    fn kvm_runs_the_guest_unless_it_is_turned_off_or_unusable() {
        let denied = || Err::<(), _>("/dev/kvm exists but this user can't open it".to_string());
        assert_eq!(pick_accel(None, Ok(())).expect("auto").0, Accel::Kvm);
        assert_eq!(pick_accel(Some(true), Ok(())).expect("on").0, Accel::Kvm);
        assert_eq!(pick_accel(Some(false), Ok(())).expect("off"), (Accel::Tcg, Some("-accel off".into())));
        let (accel, why) = pick_accel(None, denied()).expect("auto falls back");
        assert_eq!((accel, why.as_deref()), (Accel::Tcg, Some("/dev/kvm exists but this user can't open it")));
        let err = pick_accel(Some(true), denied()).expect_err("on needs KVM").to_string();
        assert!(err.starts_with("-accel on: /dev/kvm exists"), "{err}");
    }
}
