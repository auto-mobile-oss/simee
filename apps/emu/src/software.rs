//! Booting an x86_64 AVD on a Linux host. The guest runs on simee's own x86 board, in this process
//! (`emu_vmm::x86::android`, #4791): on KVM where `/dev/kvm` is usable, and on simee's own x86-64 CPU
//! (`emu_x86soft`, #4827) without it and with `-accel off`. The console port, `display.sock` and adb work as on a Mac.
//!
//! `EMU_X86_BOARD=qemu` keeps the guest in QEMU for one release (#4826, #4841), its CPU on KVM or in TCG, with emu serving
//! everything else (`emu_vmm::soft`, #55). A host that can't run simee's own CPU gets QEMU too. `EMU_X86_BOARD=native` is
//! simee's own board on KVM or nothing, and `EMU_X86_CPU=soft` simee's own CPU even beside a usable KVM.
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use emu_vmm::hv::x86::{CPU_VAR, Cpu, Engine};
use emu_vmm::soft::Accel;

use crate::{args, console, display_server, fold, instance};

/// Names the board, `native` (on KVM) or `qemu`; unset, it is simee's own on whatever CPU can run it.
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

/// Why the guest runs in QEMU and not on simee's own board.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WhyQemu {
    /// [`BOARD_VAR`]`=qemu`.
    Named,
    /// [`BOARD_VAR`]`=qemu` with `-accel off`: either one alone keeps the guest in QEMU.
    NamedAccelOff,
    /// Without KVM, or with it turned off, on a host that can't run simee's own CPU either: why not.
    NoOwnCpu { kvm: WhySoft, own: String },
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

/// The board picked for a guest.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    /// simee's own, on KVM.
    Native,
    /// simee's own, on simee's own CPU.
    Soft(Engine, WhySoft),
    Qemu(WhyQemu),
}

/// What [`CPU_VAR`] calls simee's own CPU with `engine`.
fn soft_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Translate => "soft",
        Engine::Interpret => "interpreter",
    }
}

/// The board for `-accel` (`accel`: None is auto), the one named, and the CPU that [`CPU_VAR`] asks for: simee's own, on KVM
/// wherever that is usable (`kvm`) and otherwise on simee's own CPU. QEMU is for who names it, and for a host where simee's own
/// CPU can't run (`own`). One asked for by name never turns into another, and `-accel on` is KVM or nothing.
fn pick_board(
    named: Option<Kind>,
    cpu: Option<Cpu>,
    accel: Option<bool>,
    kvm: impl FnOnce() -> std::result::Result<(), String>,
    own: impl FnOnce() -> std::result::Result<(), String>,
) -> std::result::Result<Pick, String> {
    if let Some(Cpu::Soft(engine)) = cpu {
        let asked = format!("{CPU_VAR}={} runs the guest on simee's own CPU", soft_name(engine));
        return match (named, accel) {
            (Some(Kind::Qemu), _) => Err(format!("{asked}, and {BOARD_VAR}=qemu in QEMU: unset one of them")),
            (_, Some(true)) => Err(format!("{asked}, and -accel on is KVM or nothing: drop one of them")),
            // The interpreter makes no code, and does without what the host lacks.
            _ if engine == Engine::Interpret => Ok(Pick::Soft(engine, WhySoft::Named)),
            _ => own().map(|()| Pick::Soft(engine, WhySoft::Named)).map_err(|why| format!("{CPU_VAR}=soft: {why}")),
        };
    }
    if cpu == Some(Cpu::Kvm) && named != Some(Kind::Qemu) {
        return match accel {
            Some(false) => Err(format!("{CPU_VAR}=kvm runs the guest on KVM, and -accel off without it: drop one of them")),
            _ => kvm().map(|()| Pick::Native).map_err(|why| format!("{CPU_VAR}=kvm: {why}")),
        };
    }
    let without_kvm = |why: WhySoft| match own() {
        Ok(()) => Pick::Soft(Engine::Translate, why),
        Err(own) => Pick::Qemu(WhyQemu::NoOwnCpu { kvm: why, own }),
    };
    match (named, accel) {
        (Some(Kind::Native), Some(false)) => {
            Err(format!("{BOARD_VAR}=native runs on KVM alone; drop -accel off, or unset {BOARD_VAR} to use simee's own CPU"))
        }
        (Some(Kind::Native), _) => kvm().map(|()| Pick::Native).map_err(|why| format!("{BOARD_VAR}=native: {why}")),
        (Some(Kind::Qemu), Some(false)) => Ok(Pick::Qemu(WhyQemu::NamedAccelOff)),
        (None, Some(false)) => Ok(without_kvm(WhySoft::AccelOff)),
        (Some(Kind::Qemu), _) => Ok(Pick::Qemu(WhyQemu::Named)),
        (None, Some(true)) => kvm().map(|()| Pick::Native).map_err(|why| format!("-accel on: {why}")),
        (None, None) => Ok(kvm().map_or_else(|why| without_kvm(WhySoft::NoKvm(why)), |()| Pick::Native)),
    }
}

/// [`pick_board`] for this host and environment.
fn board_here(accel: Option<bool>) -> std::result::Result<Pick, String> {
    let cpu = emu_vmm::hv::x86::named_cpu().map_err(|e| e.to_string())?;
    pick_board(named_board(std::env::var(BOARD_VAR).ok().as_deref())?, cpu, accel, kvm_device, own_cpu)
}

/// Whether simee's own CPU can run guests on this host; the error says why not.
fn own_cpu() -> std::result::Result<(), String> {
    emu_vmm::hv::x86::soft_usable().map_err(|e| format!("{e:#}"))
}

/// Says that the QEMU board lacks `what`, and how to get simee's own board, which has it.
fn not_on_qemu(what: &str, why: &WhyQemu) -> String {
    let own = match why {
        WhyQemu::Named | WhyQemu::NamedAccelOff => format!("which runs without {BOARD_VAR}=qemu: unset it"),
        WhyQemu::NoOwnCpu { kvm, own } => format!("which can't run here: {own}; and KVM: {kvm}"),
    };
    format!("{what} isn't available on the QEMU board, only on simee's own x86 board, {own}")
}

/// Why a guest that needs `missing` ([`instance::missing_in_qemu`]) can't run on the board picked.
fn refused_on_qemu(pick: &Pick, missing: Option<&str>) -> Option<String> {
    match pick {
        Pick::Qemu(why) => missing.map(|what| not_on_qemu(what, why)),
        Pick::Native | Pick::Soft(..) => None,
    }
}

/// How to have a QEMU fetched where guests need none.
const FETCH_ANYWAY: &str = "EMU_X86_BOARD=qemu fetches one";

/// Why guests here need no QEMU, so that provisioning fetches none. `None` when they do; the error is the boot's own, of
/// settings with which no guest starts.
pub fn why_no_qemu(accel: Option<bool>) -> std::result::Result<Option<String>, String> {
    Ok(match board_here(accel)? {
        Pick::Native => Some(format!("KVM is usable, so guests run on simee's own board ({FETCH_ANYWAY})")),
        Pick::Soft(_, why) => Some(format!("guests run on simee's own x86-64 CPU ({why}; {FETCH_ANYWAY})")),
        Pick::Qemu(_) => None,
    })
}

/// What a boot with `-accel` would put the guest on, for `-dry-run`, and what that boot still needs:
/// a QEMU that isn't there yet doesn't end a dry run. The error is the boot's own. `missing` is as in
/// [`refused_on_qemu`].
pub fn x86_board(accel: Option<bool>, missing: Option<&str>) -> std::result::Result<(instance::X86Board, Option<String>), String> {
    let pick = board_here(accel)?;
    if let Some(refused) = refused_on_qemu(&pick, missing) {
        return Err(refused);
    }
    let why = match pick {
        Pick::Native => return Ok((instance::X86Board::Native, None)),
        Pick::Soft(..) => return Ok((instance::X86Board::Soft, None)),
        Pick::Qemu(why) => why,
    };
    let qemu = usable_qemu(&why);
    let usable = match &qemu {
        _ if accel == Some(false) => Ok(()),
        Ok((path, _)) => kvm(path),
        Err(_) => kvm_device(),
    };
    let (cpu, _) = pick_accel(accel, usable).map_err(|e| e.to_string())?;
    Ok((instance::X86Board::Qemu { kvm: cpu == Accel::Kvm }, qemu.err()))
}

/// What runs the guest, ready to start.
enum Board {
    Qemu(std::path::PathBuf, Accel, WhyQemu),
    /// simee's own.
    Own(Cpu),
}

/// The log's line about the CPU of a guest on simee's own board.
fn own_board_line(cpu: Cpu) -> &'static str {
    match cpu {
        Cpu::Kvm => "emu: guest CPU on KVM, on simee's own x86 board",
        Cpu::Soft(Engine::Translate) => "emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board",
        Cpu::Soft(Engine::Interpret) => "emu: guest CPU is simee's own x86-64 CPU, interpreted, not KVM, on simee's own x86 board",
    }
}

/// Finds what the picked board needs, and says which CPU runs the guest.
fn board(opts: &args::Opts, pick: Pick) -> Result<Board> {
    let why = match pick {
        Pick::Native => return Ok(own_board(Cpu::Kvm)),
        Pick::Soft(engine, why) => {
            let board = own_board(Cpu::Soft(engine));
            if why != WhySoft::Named {
                eprintln!("emu: not on KVM, which is several times faster: {why}");
            }
            return Ok(board);
        }
        Pick::Qemu(why) => why,
    };
    if let WhyQemu::NoOwnCpu { own, .. } = &why {
        eprintln!("emu: simee's own x86-64 CPU can't run here, so the guest runs in QEMU: {own}");
    }
    let (qemu, (major, minor)) = usable_qemu(&why).map_err(anyhow::Error::msg)?;
    let (accel, why_tcg) = pick_accel(opts.accel, if opts.accel == Some(false) { Ok(()) } else { kvm(&qemu) })?;
    let on = match (accel, why_tcg) {
        (Accel::Kvm, _) => "KVM".to_string(),
        (Accel::Tcg, why) => format!("TCG ({})", why.unwrap_or_default()),
    };
    eprintln!("emu: software mode: QEMU {major}.{minor} at {}, guest CPU on {on}", qemu.display());
    Ok(Board::Qemu(qemu, accel, why))
}

fn own_board(cpu: Cpu) -> Board {
    eprintln!("{}", own_board_line(cpu));
    if let Some(notice) = unused_qemu(std::env::var("EMU_QEMU").ok().as_deref()) {
        eprintln!("{notice}");
    }
    Board::Own(cpu)
}

/// What a boot on simee's own board says about an `EMU_QEMU` (its value is `env_qemu`) it leaves alone.
fn unused_qemu(env_qemu: Option<&str>) -> Option<String> {
    env_qemu.filter(|q| !q.is_empty())?;
    Some(format!("emu: EMU_QEMU is set but not used: the guest runs on simee's own x86 board; {BOARD_VAR}=qemu runs it in QEMU"))
}

/// Whether a failed native boot is KVM's doing: the VM or a vCPU couldn't be made or set up. A
/// missing disk or a renderer that won't start isn't, and would fail in QEMU too.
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
    let unset = if named_board(named) == Ok(Some(Kind::Native)) { format!(", with {BOARD_VAR} unset,") } else { String::new() };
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

/// What to tell someone without a usable QEMU: why the guest needs one (what keeps KVM and simee's own
/// CPU from running it, where that is why), what is wrong with the one `found`, and how to get one. When
/// `EMU_QEMU` named that one (`explicit`), another is used only once the variable changes.
fn need_qemu(why: &WhyQemu, found: Option<&str>, explicit: bool) -> String {
    let lead = match why {
        WhyQemu::NoOwnCpu { kvm, own } => {
            format!("No KVM: {kvm}. simee's own x86-64 CPU can't run here either: {own}. That leaves QEMU 11.1 or newer")
        }
        WhyQemu::Named => format!("{BOARD_VAR}=qemu runs the guest in QEMU 11.1 or newer"),
        WhyQemu::NamedAccelOff => format!("-accel off and {BOARD_VAR}=qemu run the guest's CPU in QEMU 11.1 or newer"),
    };
    let found = found.map_or_else(|| "and none was found".to_owned(), |problem| format!("but {problem}"));
    format!("{lead}, {found}. {}", if explicit { FIX_EMU_QEMU } else { GET_QEMU })
}

/// What to do about an `EMU_QEMU` that can't run the guest: it wins over every other QEMU, so
/// fetching one changes nothing while it is set.
const FIX_EMU_QEMU: &str = "EMU_QEMU names that one, and no other is tried while it is set: point it at a qemu-system-x86_64 that is 11.1 or newer, or unset it and fetch a prebuilt one with `EMU_X86_BOARD=qemu emu -provision 36` (docs/install.md, \"Linux: Android in software mode\")";

/// How to get a QEMU. [`BOARD_VAR`]`=qemu` has `-provision` fetch it on every host: guests need none
/// otherwise ([`why_no_qemu`]).
const GET_QEMU: &str = "Distro packages don't ship one: fetch a prebuilt, patched one with `EMU_X86_BOARD=qemu emu -provision 36` (SHA-256 checked, installed beside the SDK; needs glibc 2.35 or newer), or build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh); scripts/qemu-deps.sh checks the host first, and on Debian/Ubuntu the build needs: apt-get install -y build-essential ninja-build pkg-config python3-venv python3-tomli libglib2.0-dev libpixman-1-dev libslirp-dev xz-utils), or point EMU_QEMU at a qemu-system-x86_64 that is 11.1 or newer (docs/install.md, \"Linux: Android in software mode\")";

/// The QEMU for a guest that runs in one because of `why`, checked, with its version.
fn usable_qemu(why: &WhyQemu) -> std::result::Result<(std::path::PathBuf, (u32, u32)), String> {
    let qemu = find_qemu().ok_or_else(|| need_qemu(why, None, false))?;
    let version = emu_vmm::soft::check_qemu(&qemu).map_err(|e| need_qemu(why, Some(&e.to_string()), env_qemu_set()))?;
    Ok((qemu, version))
}

/// Whether `EMU_QEMU` names the QEMU, and so is the only one tried.
pub fn env_qemu_set() -> bool {
    std::env::var("EMU_QEMU").is_ok_and(|q| !q.is_empty())
}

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
    choose_qemu(emu_vmm::soft::find_qemu(env_qemu.as_deref(), &path), env_qemu_set(), installed, |q| emu_vmm::soft::check_qemu(q).is_ok())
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

/// `-accel-check` on x86_64 Linux: usable when KVM or simee's own CPU is, or a new enough QEMU is there, with
/// what runs the guest with `-accel`, as stock prints its accelerator.
pub fn accel_check(accel: Option<bool>) -> (bool, String) {
    let why = match board_here(accel) {
        Ok(Pick::Native) => return (true, NATIVE_USABLE.into()),
        Ok(Pick::Soft(engine, why)) => return (true, soft_usable(engine, &why)),
        Ok(Pick::Qemu(why)) => why,
        Err(why) => return (false, why),
    };
    match usable_qemu(&why) {
        Ok((qemu, version)) => (true, accel_line(&qemu, version, kvm(&qemu))),
        Err(why) => (false, why),
    }
}

/// [`accel_check`]'s line for the native board.
const NATIVE_USABLE: &str = "KVM is usable; simee's own x86 board runs the guest, without QEMU";

/// [`accel_check`]'s line for simee's own CPU.
fn soft_usable(engine: Engine, why: &WhySoft) -> String {
    let why = if *why == WhySoft::Named { format!("{CPU_VAR}={}", soft_name(engine)) } else { format!("no hardware acceleration: {why}") };
    format!("simee's own x86-64 CPU runs the guest on simee's own x86 board, without KVM or QEMU ({why})")
}

/// Whether this process can run guests on KVM: `/dev/kvm` opens, has what QEMU needs, and makes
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

/// [`accel_check`]'s line for a guest in the QEMU at `path`, given whether that can use KVM.
fn accel_line(path: &std::path::Path, (major, minor): (u32, u32), kvm: std::result::Result<(), String>) -> String {
    let path = path.display();
    match kvm {
        Ok(()) => format!("software mode: QEMU {major}.{minor} on KVM at {path} with emu's devices"),
        Err(why) => {
            format!("software mode: QEMU {major}.{minor} TCG at {path} with emu's devices (no hardware acceleration: {why})")
        }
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
    let pick = board_here(opts.accel).map_err(anyhow::Error::msg)?;
    if let Some(refused) = refused_on_qemu(&pick, instance::missing_in_qemu(&avd, opts)) {
        anyhow::bail!(refused);
    }
    if let Pick::Qemu(why) = &pick {
        if opts.net_segment.is_some() {
            anyhow::bail!(not_on_qemu("-net-segment (#539)", why));
        }
        let quit = opts.quit_after_boot.map(|_| not_on_qemu("-quit-after-boot", why));
        crate::quit_after_boot::on_qemu_board(quit.as_deref(), opts.strict_flags).map_err(anyhow::Error::msg)?;
    }
    let board = board(opts, pick)?;
    opts.warn_ignored();
    if opts.shell {
        // The console's output is shown; neither board's serial port is fed from stdin yet.
        eprintln!("emu: -shell: on x86_64 Linux the guest console is shown, but stdin isn't sent to it");
    }

    let stop = Arc::new(AtomicBool::new(false));
    // A foldable, once there is one: it resets a size it forced before the guest stops.
    let foldable: Arc<std::sync::OnceLock<Arc<fold::Foldable>>> = Arc::default();
    let held = Arc::new(crate::Held::default());
    // simee's own board's; QEMU has a limit of its own.
    if let Board::Own(cpu) = board {
        crate::limit_stops(&held, opts.verbose, move |fault| fault_text(fault, cpu, std::env::var(BOARD_VAR).ok().as_deref()));
    }
    {
        let stop = stop.clone();
        let foldable = foldable.clone();
        let held = held.clone();
        std::thread::Builder::new().name("stop-watch".into()).spawn(move || {
            // QEMU gets 10 s to quit (`emu_vmm::soft`); don't outlive that by much. A second
            // signal exits at once, except while a foldable's forced size is reset (4 s at most).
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
    let inst = instance::Instance::prepare(&avd, opts, matches!(board, Board::Own(_)))?;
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
    let fold = fold::for_avd(&avd, inst.sensors.clone(), inst.display.clone(), console_port).map(Arc::new);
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
            // Always `None` here (neither x86 board has a balloon): `memory` reports the host's side,
            // and `memory target` says there is no balloon device.
            balloon: inst.balloon.clone(),
            guest_ram_bytes: inst.plan(opts).ram_bytes,
            software_mode: true,
            rotation_unknown: instance::rotation_unknown(&avd),
            // simee's own board binds its vCPUs to both on KVM. QEMU keeps its own clock and its vCPUs can't be
            // sampled, nor can those of simee's own CPU yet, so `clock` and `profile start` say so there.
            clock: if matches!(board, Board::Own(_)) { inst.clock.clone() } else { Default::default() },
            profiler: if matches!(board, Board::Own(_)) { inst.profiler.clone() } else { Default::default() },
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
    let grpc_lines = match &board {
        Board::Own(_) => crate::start_grpc(&inst, opts),
        Board::Qemu(_, _, why) => {
            // No sound device there, so audio calls would hang or record nothing.
            let asked = crate::grpc::wanted(opts.grpc, std::env::var(crate::grpc::GRPC_VAR).ok().as_deref());
            if !matches!(asked, Ok(None)) {
                eprintln!("emu: gRPC not started: {}", not_on_qemu("it", why));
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
        Board::Own(cpu) => run_own(&inst, opts, cpu, launched, &stop, fold.as_ref())?,
        Board::Qemu(qemu, accel, _) => {
            let mut cfg = inst.soft_config(opts, qemu, accel, held.qemu_pid.clone())?;
            fold::announce_at_boot(&mut cfg.on_guest_event, fold.as_ref());
            let ended = emu_vmm::soft::run(cfg, stop)?;
            inst.new_disks.keep();
            match ended {
                // 130 or 143 when a signal stopped it.
                emu_vmm::soft::Exit::PowerOff | emu_vmm::soft::Exit::Stopped => crate::on_signal::stopped_code(),
                emu_vmm::soft::Exit::Failed(why) => {
                    eprintln!("emu: {why}");
                    1
                }
            }
        }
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
        let qemu = std::path::Path::new("/q/qemu-system-x86_64");
        assert_eq!(
            accel_line(qemu, (11, 1), Err("/dev/kvm doesn't exist".into())),
            "software mode: QEMU 11.1 TCG at /q/qemu-system-x86_64 with emu's devices (no hardware acceleration: /dev/kvm doesn't exist)"
        );
        assert_eq!(accel_line(qemu, (11, 1), Ok(())), "software mode: QEMU 11.1 on KVM at /q/qemu-system-x86_64 with emu's devices");
    }

    /// [`pick_board`] without [`CPU_VAR`], on a host with KVM or without, and with simee's own CPU or without.
    fn pick(named: Option<Kind>, accel: Option<bool>, kvm: bool, own: bool) -> std::result::Result<Pick, String> {
        let has = |there: bool, what: &str| if there { Ok(()) } else { Err(what.to_owned()) };
        pick_board(named, None, accel, || has(kvm, "no /dev/kvm"), || has(own, "no SSE4_2"))
    }

    fn no_kvm() -> WhySoft {
        WhySoft::NoKvm("no /dev/kvm".into())
    }

    #[test]
    fn kvm_runs_the_guest_and_simees_own_cpu_without_it_and_a_named_board_never_falls_back() {
        use WhyQemu::{Named, NamedAccelOff};
        for (var, named) in [(None, None), (Some(""), None), (Some("qemu"), Some(Kind::Qemu)), (Some(" native "), Some(Kind::Native))] {
            assert_eq!(named_board(var), Ok(named), "{var:?}");
        }
        assert_eq!(named_board(Some("kvm")), Err("EMU_X86_BOARD=kvm: use native or qemu".into()));
        let soft = |why| Ok(Pick::Soft(Engine::Translate, why));
        for (named, accel, with_kvm, without) in [
            (None, None, Ok(Pick::Native), soft(no_kvm())),
            (None, Some(true), Ok(Pick::Native), Err("-accel on: no /dev/kvm")),
            (None, Some(false), soft(WhySoft::AccelOff), soft(WhySoft::AccelOff)),
            (Some(Kind::Qemu), None, Ok(Pick::Qemu(Named)), Ok(Pick::Qemu(Named))),
            (Some(Kind::Qemu), Some(false), Ok(Pick::Qemu(NamedAccelOff)), Ok(Pick::Qemu(NamedAccelOff))),
            (Some(Kind::Native), None, Ok(Pick::Native), Err("EMU_X86_BOARD=native: no /dev/kvm")),
            (Some(Kind::Native), Some(true), Ok(Pick::Native), Err("EMU_X86_BOARD=native: no /dev/kvm")),
        ] {
            assert_eq!(pick(named, accel, true, true), with_kvm.map_err(str::to_owned), "{named:?} {accel:?} with KVM");
            assert_eq!(pick(named, accel, false, true), without.map_err(str::to_owned), "{named:?} {accel:?} without");
        }
        let why = pick(Some(Kind::Native), Some(false), true, true).expect_err("no KVM asked");
        assert!(why.contains("drop -accel off") && why.contains("simee's own CPU"), "{why}");
    }

    #[test]
    fn qemu_runs_the_guest_unasked_only_where_neither_kvm_nor_simees_own_cpu_can() {
        let qemu = |kvm| Ok(Pick::Qemu(WhyQemu::NoOwnCpu { kvm, own: "no SSE4_2".into() }));
        assert_eq!(pick(None, None, false, false), qemu(no_kvm()));
        assert_eq!(pick(None, Some(false), true, false), qemu(WhySoft::AccelOff), "KVM is there, but turned off");
        assert_eq!(pick(None, None, true, false), Ok(Pick::Native), "KVM needs nothing of simee's own CPU");
        for kvm in [true, false] {
            for own in [true, false] {
                for accel in [None, Some(false), Some(true)] {
                    let got = pick(None, accel, kvm, own);
                    let neither = !own && (accel == Some(false) || !kvm);
                    assert_eq!(matches!(got, Ok(Pick::Qemu(_))), neither && accel != Some(true), "{accel:?} {kvm} {own}: {got:?}");
                }
            }
        }
    }

    #[test]
    fn simees_own_cpu_asked_for_by_name_never_looks_for_kvm_or_turns_into_qemu() {
        for engine in [Engine::Translate, Engine::Interpret] {
            let pick = |named, accel, own| pick_board(named, Some(Cpu::Soft(engine)), accel, || panic!("KVM was looked for"), || own);
            for named in [None, Some(Kind::Native)] {
                for accel in [None, Some(false)] {
                    assert_eq!(pick(named, accel, Ok(())), Ok(Pick::Soft(engine, WhySoft::Named)), "{named:?} {accel:?}");
                    // Before the boot has started anything, and without a fallback.
                    let lacking = match engine {
                        Engine::Translate => Err("EMU_X86_CPU=soft: no SSE4_2".to_owned()),
                        Engine::Interpret => Ok(Pick::Soft(engine, WhySoft::Named)),
                    };
                    assert_eq!(pick(named, accel, Err("no SSE4_2".into())), lacking, "{named:?} {accel:?}");
                }
                let why = pick(named, Some(true), Ok(())).expect_err("KVM or nothing");
                assert!(why.contains("-accel on") && why.contains(&format!("EMU_X86_CPU={}", soft_name(engine))), "{why}");
            }
            for accel in [None, Some(false), Some(true)] {
                let why = pick(Some(Kind::Qemu), accel, Ok(())).expect_err("two CPUs");
                assert!(why.contains("EMU_X86_BOARD=qemu"), "{why}");
            }
        }
    }

    #[test]
    fn kvm_asked_for_by_name_never_turns_into_simees_own_cpu() {
        let pick = |named, accel, kvm: bool| {
            let kvm = || if kvm { Ok(()) } else { Err("no /dev/kvm".to_owned()) };
            pick_board(named, Some(Cpu::Kvm), accel, kvm, || panic!("simee's own CPU was looked at"))
        };
        for named in [None, Some(Kind::Native)] {
            for accel in [None, Some(true)] {
                assert_eq!(pick(named, accel, true), Ok(Pick::Native), "{named:?} {accel:?}");
                assert_eq!(pick(named, accel, false), Err("EMU_X86_CPU=kvm: no /dev/kvm".into()), "{named:?} {accel:?}");
            }
            assert!(pick(named, Some(false), true).expect_err("both").contains("-accel off"));
        }
        // QEMU has its own way to KVM.
        assert_eq!(pick(Some(Kind::Qemu), None, false), Ok(Pick::Qemu(WhyQemu::Named)));
    }

    #[test]
    fn this_host_runs_simees_own_cpu() {
        // Every x86-64 machine that tests simee has what it needs.
        assert_eq!(own_cpu(), Ok(()));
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
        assert!(line.contains("without KVM or QEMU") && line.contains("no hardware acceleration: no /dev/kvm"), "{line}");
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
    fn a_missing_qemu_leads_with_why_one_is_needed_and_names_a_command_that_fetches_it() {
        let denied = "/dev/kvm exists but this user can't open it. Add yourself to the `kvm` group.";
        let neither = || WhyQemu::NoOwnCpu { kvm: WhySoft::NoKvm(denied.into()), own: "no SSE4_2".into() };
        let no_kvm = need_qemu(&neither(), None, false);
        assert!(
            no_kvm.starts_with(
                "No KVM: /dev/kvm exists but this user can't open it. Add yourself to the `kvm` group. simee's own x86-64 CPU can't run here either: no SSE4_2. That leaves QEMU 11.1 or newer, and none was found. "
            ),
            "{no_kvm}"
        );
        // Where KVM may well be usable, nothing says it isn't.
        for (why, lead) in [(WhyQemu::Named, "EMU_X86_BOARD=qemu runs"), (WhyQemu::NamedAccelOff, "-accel off and EMU_X86_BOARD=qemu run")]
        {
            let line = need_qemu(&why, None, false);
            assert!(line.starts_with(lead) && !line.contains("/dev/kvm") && line.ends_with(GET_QEMU), "{line}");
        }
        let old = need_qemu(&neither(), Some("/usr/bin/q is QEMU 6.2"), false);
        assert!(old.starts_with("No KVM: /dev/kvm exists") && old.contains(", but /usr/bin/q is QEMU 6.2. "), "{old}");
        for want in [
            "`EMU_X86_BOARD=qemu emu -provision 36`",
            "11.1 or newer",
            "scripts/qemu-build.sh",
            "scripts/qemu-deps.sh",
            "apt-get install -y",
            "ninja-build",
            "libslirp-dev",
            "EMU_QEMU",
            "docs/install.md",
        ] {
            assert!(no_kvm.contains(want), "{want} missing from: {no_kvm}");
        }
        assert!(!GET_QEMU.contains("install it"), "distro packages are older than 11.1");
    }

    #[test]
    fn a_bad_emu_qemu_is_to_be_unset_or_corrected_since_it_wins_over_a_fetched_one() {
        let line = need_qemu(&WhyQemu::Named, Some("running /gone/q: No such file or directory"), true);
        assert!(line.starts_with("EMU_X86_BOARD=qemu runs the guest in QEMU 11.1 or newer, but running /gone/q: No such file"), "{line}");
        let unset = line.find("unset it").expect("says to unset it");
        assert!(line.contains("point it at a qemu-system-x86_64") && line.contains("no other is tried while it is set"), "{line}");
        assert!(line.find("emu -provision").is_some_and(|fetch| unset < fetch), "fetching alone changes nothing: {line}");
    }

    #[test]
    fn what_only_simees_own_board_has_says_how_to_get_that_board() {
        let line = |why| not_on_qemu("-net-segment", &why);
        let neither = line(WhyQemu::NoOwnCpu { kvm: no_kvm(), own: "no SSE4_2".into() });
        assert_eq!(
            neither,
            "-net-segment isn't available on the QEMU board, only on simee's own x86 board, which can't run here: no SSE4_2; and KVM: no /dev/kvm"
        );
        for why in [WhyQemu::Named, WhyQemu::NamedAccelOff] {
            assert!(line(why).ends_with("which runs without EMU_X86_BOARD=qemu: unset it"));
        }
    }

    #[test]
    fn a_guest_that_needs_what_qemu_lacks_is_refused_there_alone() {
        let missing = Some("the sound card");
        let refused = refused_on_qemu(&Pick::Qemu(WhyQemu::Named), missing).expect("refused");
        assert!(refused.starts_with("the sound card isn't available on the QEMU board"), "{refused}");
        assert_eq!(refused_on_qemu(&Pick::Qemu(WhyQemu::Named), None), None);
        assert_eq!(refused_on_qemu(&Pick::Native, missing), None);
        assert_eq!(refused_on_qemu(&Pick::Soft(Engine::Translate, WhySoft::AccelOff), missing), None);
        // Without KVM such a guest runs, on simee's own CPU. (Unless the environment names another board or CPU.)
        if std::env::var_os(BOARD_VAR).is_none() && std::env::var_os(CPU_VAR).is_none() {
            assert_eq!(x86_board(Some(false), missing), Ok((instance::X86Board::Soft, None)));
        }
    }

    #[test]
    fn an_emu_qemu_left_alone_is_said_once_with_the_way_to_use_it() {
        assert_eq!(unused_qemu(None), None);
        assert_eq!(unused_qemu(Some("")), None);
        let line = unused_qemu(Some("/opt/q")).expect("a notice");
        assert!(line.contains("EMU_QEMU is set but not used") && line.contains("EMU_X86_BOARD=qemu") && !line.contains('\n'), "{line}");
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
