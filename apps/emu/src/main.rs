//! `emu`: boots an Android Virtual Device with the simee VMM.
//!
//! Accepts the SDK `emulator` command line (single-dash flags, `-avd NAME` or `@NAME`) so
//! existing tooling can launch it unchanged; flags that don't apply yet are accepted and
//! reported once with `-verbose`.

mod args;
// The policy and its steps build and test everywhere; only a hypervisor boot runs them.
#[cfg_attr(not(hv), allow(dead_code))]
mod authorize;
// The VMM and everything that drives it exist only where a hypervisor backend does (`build.rs`:
// Hypervisor.framework on Apple silicon, KVM on arm64 Linux); elsewhere `emu` still lists,
// creates and provisions AVDs. The renderer is Apple silicon only so far.
mod console;
// Builds and tests everywhere; only a boot serves it.
#[cfg_attr(not(hv), allow(dead_code))]
mod display_server;
// Builds and tests everywhere; only a boot serves it.
#[cfg_attr(not(boots), allow(dead_code))]
mod drive;
#[cfg_attr(not(boots), allow(dead_code))]
mod first_boot;
#[cfg_attr(not(boots), allow(dead_code))]
mod fold;
mod golden;
// Builds and tests everywhere; only a boot on emu's own board serves it.
#[cfg_attr(not(boots), allow(dead_code))]
mod grpc;
// Builds and tests everywhere; only a boot on emu's own board serves it.
#[cfg_attr(not(boots), allow(dead_code))]
mod grpc_machine;
#[cfg(windows)]
mod host_windows;
mod instance;
#[cfg_attr(not(boots), allow(dead_code))]
mod locale;
#[cfg_attr(not(boots), allow(dead_code))]
mod netsim;
mod on_signal;
#[cfg_attr(not(soft), allow(dead_code))]
mod profile;
mod provision;
#[cfg_attr(not(hv), allow(dead_code))]
mod quit_after_boot;
#[cfg_attr(not(boots), allow(dead_code))]
mod refresh_rate;
#[cfg(boots)]
mod renderer_check;
#[cfg_attr(not(boots), allow(dead_code))]
mod report_console;
#[cfg(test)]
mod sdk_root;
#[cfg(soft)]
mod software;
mod stock_console;
// The driver probes are Apple silicon's; every host that boots runs its load check on this module's
// child runner (`renderer_check`).
#[cfg(boots)]
#[cfg_attr(not(hv_hvf), allow(dead_code))]
mod vkprobe;

#[cfg(windows)]
use host_windows::raise_nofile;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

/// macOS's `OPEN_MAX`: the most open files `setrlimit` grants a process there whatever its hard
/// limit says, and room for the NAT's flow caps and the rest of emu.
#[cfg_attr(not(unix), allow(dead_code))]
const NOFILE_WANT: u64 = 10240;

/// Raises the soft open-file limit (256 by default on macOS) toward the hard one, up to
/// [`NOFILE_WANT`]: each of the guest's network flows is a host socket of this process, and
/// running out also fails the console's and the adb bridge's `accept`. Never lowers it. Returns
/// the soft limit in force.
#[cfg(unix)]
fn raise_nofile() -> u64 {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let cur = getrlimit(Resource::Nofile);
    let soft = cur.current.unwrap_or(u64::MAX);
    let want = cur.maximum.unwrap_or(u64::MAX).min(NOFILE_WANT);
    if soft >= want {
        return soft;
    }
    match setrlimit(Resource::Nofile, Rlimit { current: Some(want), maximum: cur.maximum }) {
        Ok(()) => want,
        Err(e) => {
            eprintln!("emu: warning: the open-file limit stays {soft} ({e}): the guest gets fewer network flows");
            soft
        }
    }
}

/// How often a running instance no adb server lists tells the server about itself again.
#[cfg(boots)]
const ADB_REANNOUNCE: std::time::Duration = std::time::Duration::from_secs(5);

/// One turn of the `adb-announce` thread (the main loop's and software mode's): follow the adb
/// server's device list for as long as it lists this instance (no timer), then, once it doesn't,
/// wait `pause` and tell the server again.
#[cfg(boots)]
fn adb_announce_turn(follow: impl FnOnce() -> bool, pause: impl FnOnce(), announce: impl FnOnce()) {
    follow();
    pause();
    announce();
}

/// How long a stop may take before the stop watcher exits the process anyway.
#[cfg_attr(not(hv), allow(dead_code))]
const SHUTDOWN_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What an overrun stop waits, past logcat's drain, for an orderly exit already writing out its
/// logs.
#[cfg(hv)]
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// How long an overrun stop's messages may take to write: stderr can be a pipe nobody reads.
#[cfg(boots)]
const LAST_WORDS_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The teardown step once the machine is down (`emu_vmm::teardown_step`), and the start of each
/// of [`exit_after_stop`]'s steps' names (`Shutdown`), so `-verbose` names a slow one (#838).
#[cfg_attr(not(boots), allow(dead_code))]
const EXITING: &str = "exiting after the machine stopped";

/// Whether teardown step `step` is the orderly exit's: [`EXITING`] or one of its steps.
#[cfg_attr(not(boots), allow(dead_code))]
fn exiting(step: &str) -> bool {
    step.strip_prefix(EXITING).is_some_and(|rest| rest.is_empty() || rest.starts_with(": "))
}

/// What emu prints when a stop overran `limit`: the teardown step it was waiting for (as
/// `emu_vmm::teardown_status` gives it) and for how long.
#[cfg_attr(not(boots), allow(dead_code))]
fn overrun_line(limit: std::time::Duration, step: Option<(String, std::time::Duration)>) -> String {
    let limit = limit.as_secs();
    match step {
        Some((what, t)) => format!("shutdown took over {limit} s ({what}, for {:.1} s); exiting", t.as_secs_f64()),
        None => format!("shutdown took over {limit} s (the machine had not started tearing down); exiting"),
    }
}

/// Ends a process whose stop overran `limit`: says `why` it stopped and what it waited for, and with
/// `-verbose` the exit counts, unless the orderly path, which prints them once the machine is down,
/// got that far.
#[cfg(boots)]
fn exit_overrun(limit: std::time::Duration, code: i32, why: Option<String>, held: &std::sync::Arc<Held>, verbose: bool) -> ! {
    let last = held.clone();
    let (saying, said) = std::sync::mpsc::channel::<()>();
    let _ = std::thread::Builder::new().name("exit-overrun".into()).spawn(move || {
        if said.recv_timeout(LAST_WORDS_LIMIT) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            return;
        }
        // `exit_forced` without a word on stderr, whose lock the stuck message holds.
        if let Some(spool) = last.logcat.get() {
            spool.drain(instance::LOGCAT_DRAIN_LIMIT);
        }
        let mut steps = Forced(&last);
        steps.remove_advertisement();
        steps.exit(code)
    });
    if let Some(why) = why {
        eprintln!("emu: {why}");
    }
    let step = emu_vmm::teardown_status();
    let counts = verbose && step.as_ref().is_none_or(|(s, _)| !exiting(s));
    eprintln!("emu: {}", overrun_line(limit, step));
    if let Some(exits) = emu_vmm::exit_counts().filter(|_| counts) {
        for line in exit_lines(&exits) {
            eprintln!("emu: {line}");
        }
    }
    drop(saying);
    exit_forced(code, &mut Forced(held))
}

/// Gives each step of taking a stopped machine down a limit, a disk's last writes aside, whatever
/// stopped it: a signal, the console's `kill`, `-quit-after-boot`, or the guest's own power-off, reset
/// or fault (#5170). `fault` is what to print for a fault's message.
#[cfg(boots)]
fn limit_stops(held: &std::sync::Arc<Held>, verbose: bool, fault: impl Fn(String) -> String + Send + Sync + 'static) {
    let held = held.clone();
    // Whoever asked for the stop waits as long as the disks take (`Running::writing_out`).
    emu_vmm::on_disk_release(emu_avd::mark_writing_out);
    emu_vmm::on_teardown_overrun(move |reason| {
        let why = match reason {
            emu_vmm::StopReason::Fault(msg) => Some(format!("guest fault: {}", fault(msg.clone()))),
            emu_vmm::StopReason::Reset => Some("the guest can't reboot: the machine it ran on didn't stop".into()),
            _ => None,
        };
        exit_overrun(emu_vmm::TEARDOWN_STEP_LIMIT, overrun_code(on_signal::stopped_code()), why, &held, verbose)
    });
}

/// The exit code of a stop that overran: the signal's when one started it (`stopped` is
/// `on_signal::stopped_code`), else 1, never the 0 that tells a script (or `emu`'s golden build)
/// that the machine went down in order.
#[cfg_attr(not(boots), allow(dead_code))]
fn overrun_code(stopped: i32) -> i32 {
    if stopped == 0 { 1 } else { stopped }
}

/// `-verbose`'s lines once a machine has stopped: why, its exit counts and what logcat lost.
#[cfg(boots)]
fn print_stopped(out: &emu_vmm::Outcome, logcat: Option<&emu_vmm::virtio::console::Spool>) {
    eprintln!("emu: stopped after {:.1}s: {:?}", out.uptime.as_secs_f64(), out.reason);
    for line in exit_lines(&out.exits) {
        eprintln!("emu: {line}");
    }
    if out.kernel_notifies > 0 {
        eprintln!("emu:   virtio notifies completed in the kernel (ioeventfd): {}", out.kernel_notifies);
    }
    if let Some(spool) = logcat {
        eprintln!("emu:   logcat bytes dropped (its output fell behind): {}", spool.dropped());
    }
}

/// `-verbose`'s exit-count lines, one per vCPU, without the zero counters.
#[cfg_attr(not(boots), allow(dead_code))]
fn exit_lines(exits: &[Vec<(&'static str, u64)>]) -> Vec<String> {
    exits
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let counts: Vec<String> = e.iter().filter(|(_, n)| *n > 0).map(|(k, n)| format!("{k}={n}")).collect();
            format!("  vcpu{i}: {}", counts.join(" "))
        })
        .collect()
}

/// The steps between a machine that stopped and the process's exit, which [`exit_after_stop`]
/// runs in this order (#829).
#[cfg_attr(not(boots), allow(dead_code))]
trait Exiting {
    /// `emu.log` (stdout and stderr) and `console.log`.
    fn flush_logs(&mut self);
    /// The running-instance file (`console::Advertisement`).
    fn remove_advertisement(&mut self);
    /// `<avd>/simee/display.sock` and this process's frame rings.
    fn remove_display_socket(&mut self);
    /// Removes this process's audio tee ring, if a recorder left it held.
    fn remove_audio_tee(&mut self);
    /// Ends the process with `code`.
    fn exit(&mut self, code: i32) -> !;
}

/// Ends a process whose machine stopped (a signal, the console's `kill`, the guest's power-off or
/// a fault): its logs written out, its advertisement and display socket removed, then `_exit` with
/// the code it always had. No C++ static destructor runs, so the renderer's can't race threads the
/// guest started in it (a crash or a hang at exit).
#[cfg_attr(not(boots), allow(dead_code))]
fn exit_after_stop(code: i32, steps: &mut impl Exiting) -> ! {
    steps.flush_logs();
    steps.remove_advertisement();
    steps.remove_display_socket();
    steps.remove_audio_tee();
    steps.exit(code)
}

/// A forced exit (a second signal, or a stop that overran its limit) while the teardown
/// may be stuck in native code: the logs written out and the advertisement removed, as
/// [`exit_after_stop`] does first, then `_exit`. It leaves the display socket to whoever owns it
/// (a front end finds it stale) and the audio tee's ring to the next emu's stale-ring sweep, and,
/// like the orderly exit, runs no static destructor (the renderer's, while threads are stuck in
/// it).
#[cfg_attr(not(boots), allow(dead_code))]
fn exit_forced(code: i32, steps: &mut impl Exiting) -> ! {
    steps.flush_logs();
    steps.remove_advertisement();
    steps.exit(code)
}

/// What both exits share: the orderly one after the machine stops and the stop watcher's forced
/// one. Whichever comes first removes the advertisement.
#[cfg(boots)]
#[derive(Default)]
struct Held {
    advert: std::sync::Mutex<Option<console::Advertisement>>,
    /// The instance's logcat spool, once it has one (a forced exit drains it).
    logcat: std::sync::OnceLock<emu_vmm::virtio::console::Spool>,
    /// The pid of the QEMU that runs the guest (`EMU_X86_BOARD=qemu`), 0 without one: a forced exit kills it.
    #[cfg(soft)]
    qemu_pid: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(boots)]
impl Held {
    #[cfg(test)]
    fn with_advert(advert: Option<console::Advertisement>) -> Held {
        Held { advert: std::sync::Mutex::new(advert), ..Held::default() }
    }

    fn take_advert(&self) -> Option<console::Advertisement> {
        self.advert.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Removes the advertisement when `boot` returns early (an error after it was written): the stop
/// watcher keeps [`Held`] for the life of the process, so nothing else would. The exits
/// (`exit_after_stop`, `exit_forced`) remove it in their own order and `_exit`, so this never
/// runs on them.
#[cfg(boots)]
struct AdvertGuard<'a>(&'a Held);

#[cfg(boots)]
impl Drop for AdvertGuard<'_> {
    fn drop(&mut self) {
        drop(self.0.take_advert());
    }
}

/// What a booted instance holds until it exits.
#[cfg(boots)]
struct Shutdown<'a> {
    inst: &'a instance::Instance,
    held: &'a Held,
    /// The AVD directory, where the audio tee's ring is.
    avd_dir: &'a std::path::Path,
    display: Option<display_server::DisplayServer>,
    /// `-verbose`: each step that takes over `emu_vmm::SLOW_TEARDOWN_STEP` is printed.
    verbose: bool,
}

#[cfg(boots)]
impl Shutdown<'_> {
    /// Marks exit step `what`.
    fn step(&self, what: &str) {
        emu_vmm::teardown_step(Some(&format!("{EXITING}: {what}")), self.verbose);
    }
}

#[cfg(boots)]
impl Exiting for Shutdown<'_> {
    fn flush_logs(&mut self) {
        self.step("flushing the logs");
        self.inst.flush_logs();
    }
    fn remove_advertisement(&mut self) {
        self.step("removing the advertisement");
        // Dropped, not only its file removed: its Drop stops whatever keeps the file current
        // before removing it, so nothing writes it back.
        drop(self.held.take_advert());
    }
    fn remove_display_socket(&mut self) {
        self.step("removing the display socket");
        drop(self.display.take());
    }
    fn remove_audio_tee(&mut self) {
        self.step("removing the audio tee's ring");
        console::remove_audio_tee_ring(self.avd_dir);
    }
    fn exit(&mut self, code: i32) -> ! {
        // Ends the last step, so a slow one is printed (stderr is unbuffered).
        emu_vmm::teardown_step(None, self.verbose);
        emu_hvf::host::exit_now(code)
    }
}

/// The stop watcher's side of [`Held`], for [`exit_forced`] (a hypervisor boot's and software
/// mode's).
#[cfg(boots)]
struct Forced<'a>(&'a Held);

#[cfg(boots)]
impl Exiting for Forced<'_> {
    fn flush_logs(&mut self) {
        // console.log is written unbuffered; logcat's queue and stderr are what's held (stdout's
        // lock may be held by a stuck logcat writer, and its lines already flushed).
        instance::flush_output(self.0.logcat.get(), true);
        #[cfg(soft)]
        emu_vmm::soft::kill_qemu(&self.0.qemu_pid);
    }
    fn remove_advertisement(&mut self) {
        drop(self.0.take_advert());
    }
    fn remove_display_socket(&mut self) {
        // Never called (`exit_forced`): the main thread owns the display server.
    }
    fn remove_audio_tee(&mut self) {
        // Never called (`exit_forced`): the next emu's stale-ring sweep removes it.
    }
    fn exit(&mut self, code: i32) -> ! {
        emu_hvf::host::exit_now(code)
    }
}

fn main() -> ExitCode {
    // Before any thread has a heap of its own.
    #[cfg(target_os = "linux")]
    emu_hvf::host::share_heaps();
    // Before any thread is classed: a farm of headless devices runs one class lower (#2721).
    let farm = match farm_qos(std::env::var(QOS_VAR).ok().as_deref()) {
        Ok(farm) => farm,
        Err(why) => {
            eprintln!("emu: warning: {why}");
            false
        }
    };
    if farm {
        emu_hvf::host::set_farm_profile();
    }
    // Before any thread starts: a shell-started process has no role, and the kernel flattens
    // UserInteractive threads (vCPUs, frame path) to the default priority (#1641).
    if switch_on(std::env::var(ROLE_VAR).ok().as_deref()) {
        emu_hvf::host::set_foreground_role();
    }
    // The main thread sets up the machine and then waits for the stop; the display socket and the
    // console have their own threads. With the role and no class of its own it would run at 47
    // with the vCPUs; in the farm profile it takes the frame path's lowered class like every
    // other thread emu classes, so no thread of emu's is left above the vCPUs.
    if farm {
        emu_hvf::host::set_frame_thread();
    }
    // Also before any thread starts: the GPU renderer's threads, which emu doesn't create, start
    // at user-initiated instead of the default class a host compile's threads share (#1645).
    if switch_on(std::env::var(RENDER_QOS_VAR).ok().as_deref()) {
        emu_hvf::host::class_new_threads(emu_hvf::host::Qos::UserInitiated);
    }
    match real_main() {
        Ok(code) => code,
        // An unknown flag: stock's own two lines and exit status 1, so a script sees what stock says.
        Err(e) if e.downcast_ref::<args::UnknownOption>().is_some() => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("emu: error: {e:#}");
            // An unsigned emu: the full command, with a plist that exists outside a checkout (#2368).
            if format!("{e:#}").contains("HV_DENIED")
                && let Ok(exe) = std::env::current_exe()
            {
                eprintln!("emu: {}", sim_core::emu_help::sign_hint(sim_core::state_dir::state_dir().as_deref(), &exe));
            }
            ExitCode::FAILURE
        }
    }
}

/// Turns off the foreground application role, and with it the priority of every
/// UserInteractive and UserInitiated thread, when `0`, `off` or `false` (#1641): for A/B runs.
const ROLE_VAR: &str = "SIMEE_EMU_ROLE";

/// Turns off the user-initiated start class for threads emu doesn't create when `0`, `off` or
/// `false` (#1645).
const RENDER_QOS_VAR: &str = "SIMEE_EMU_RENDER_QOS";

/// `farm` runs every thread emu classes one class lower (`emu_hvf::host::set_farm_profile`):
/// vCPUs, the main thread and the frame path at UserInitiated, device workers and the renderer's
/// threads at Utility (#2721). Unset, empty or `default`: the classes of one watched device.
const QOS_VAR: &str = "SIMEE_EMU_QOS";

/// Whether [`QOS_VAR`] asks for the farm profile; another word is an error that says what it
/// takes (the caller warns and keeps the default).
fn farm_qos(var: Option<&str>) -> Result<bool, String> {
    match var.map(str::trim) {
        None | Some("") => Ok(false),
        Some(v) if v.eq_ignore_ascii_case("default") => Ok(false),
        Some(v) if v.eq_ignore_ascii_case("farm") => Ok(true),
        Some(v) => Err(format!("{QOS_VAR}={v} isn't a thread QoS profile (it takes farm or default); running the default")),
    }
}

/// `-verbose`'s line naming the thread QoS profile that runs.
#[cfg_attr(not(hv), allow(dead_code))]
fn qos_profile_line(farm: bool) -> String {
    let profile = if farm {
        "farm (vCPUs, main thread and frame path user-initiated; device workers and renderer utility)"
    } else {
        "default (vCPUs and frame path user-interactive; device workers and renderer user-initiated)"
    };
    format!("thread QoS profile: {profile}; set with {QOS_VAR}=farm|default")
}

/// Whether a startup switch ([`ROLE_VAR`], [`RENDER_QOS_VAR`]) is on: on unless its variable is
/// `0`, `off` or `false`.
fn switch_on(var: Option<&str>) -> bool {
    !matches!(var.map(str::trim), Some("0" | "off" | "false"))
}

/// `-create-avd`: writes the AVD shaped like its image's form factor (a round watch, a TV, an XR
/// headset, ...), with the requested hardware on top, warning if its image is missing. Then its
/// image's golden user data (`golden.rs`) unless `-no-golden`; with `-require-golden` the exit
/// status says whether there is one.
/// Fails unless the system image at `sysdir` (absolute, or relative to the SDK) is installed.
fn require_image(env: &emu_avd::Env, name: &str, sysdir: &str) -> Result<()> {
    let image = {
        let p = std::path::Path::new(sysdir);
        if p.is_absolute() { p.to_path_buf() } else { env.sdk_or_default().join(p) }
    };
    if !image.join("kernel-ranchu").is_file() && !image.join("system.img").is_file() {
        let fix = provision::provision_command(sysdir)
            .map_or_else(|| "install a system image there".to_string(), |c| format!("install it with `{c}`"));
        bail!("the system image {} isn't installed, so AVD '{name}' was not created ({fix})", image.display());
    }
    Ok(())
}

fn create_avd(env: &emu_avd::Env, name: &str, sysdir: &str, opts: &args::Opts) -> Result<()> {
    let mut spec = env.new_avd_for_image(name, sysdir);
    // The profile first, so an explicit -lcd, -cores or -memory still wins over it.
    if let Some(profile) = &opts.profile {
        spec = spec.with_profile(profile)?;
    }
    if let Some(lcd) = opts.lcd {
        spec = spec.with_lcd(lcd);
    }
    if let Some(c) = opts.cores {
        spec.cores = c;
    }
    if let Some(m) = opts.memory_mb {
        spec.ram_mb = m;
    }
    // Refuse before writing anything, not after: an AVD whose image is missing can't boot.
    require_image(env, name, sysdir)?;
    let dir = env.create_avd(&spec)?;
    println!("created {name} at {}", dir.display());
    // Started from its image's settled user data (booting the image once if it has none): after
    // the AVD is reported created, which it is whatever happens next.
    golden::start_from_golden(env, name, opts)
}

/// The two steps `real_main` takes before anything else, so a test can record their order.
trait EarlySteps {
    /// `emu __die-with-parent <pid> -- <command…>` (software mode only): runs QEMU, dying with
    /// its parent (`emu_vmm::soft::die_with_parent`).
    #[cfg(soft)]
    fn die_with_parent(&mut self, parent: &str, command: &[String]) -> ExitCode;
    /// `SIMEE_FRAME_TRACE=<prefix>`: per-stage frame times (docs/android.md "Performance notes").
    fn enable_frame_trace(&mut self);
}

struct RealEarly;

impl EarlySteps for RealEarly {
    #[cfg(soft)]
    fn die_with_parent(&mut self, parent: &str, command: &[String]) -> ExitCode {
        eprintln!("emu: {}", emu_vmm::soft::die_with_parent(parent.parse().unwrap_or(0), command));
        ExitCode::FAILURE
    }

    fn enable_frame_trace(&mut self) {
        emu_proto::frame_trace::enable_from_env("emu", sim_hostclock::mono_ns);
    }
}

/// The wrapper dispatch comes first and ends the process: the wrapper isn't the emulator, and a
/// trace writer started before it would leave a header-only file the analysis glob picks up.
/// Only a command line that isn't the wrapper's goes on to the frame trace (`Some` is the exit).
fn early_steps(raw: &[String], steps: &mut impl EarlySteps) -> Option<ExitCode> {
    #[cfg(soft)]
    if let [_, cmd, parent, sep, command @ ..] = raw
        && cmd == "__die-with-parent"
        && sep == "--"
    {
        return Some(steps.die_with_parent(parent, command));
    }
    let _ = raw;
    steps.enable_frame_trace();
    None
}

fn real_main() -> Result<ExitCode> {
    let launched = std::time::Instant::now();
    let raw: Vec<String> = std::env::args().collect();
    if let Some(code) = early_steps(&raw, &mut RealEarly) {
        return Ok(code);
    }
    // First, before any thread exists.
    let signals = on_signal::shutdown_signals();
    // Before the NAT sizes its flow caps from it.
    raise_nofile();
    // Internal: `emu -probe-load <lib64>` (see renderer_check.rs).
    #[cfg(boots)]
    if let [_, flag, lib64] = raw.as_slice()
        && flag == renderer_check::FLAG
    {
        renderer_check::child(std::path::Path::new(lib64));
    }
    // Internal: `emu -probe-vulkan <lib64>`, `emu -probe-kosmickrisp <lib64>` and
    // `emu -warm-renderer <lib64>` (see vkprobe.rs).
    #[cfg(hv_hvf)]
    {
        let raw: Vec<String> = std::env::args().collect();
        let child: Option<fn(&std::path::Path) -> bool> = match raw.get(1).map(String::as_str) {
            Some("-probe-vulkan") => Some(vkprobe::probe),
            Some("-probe-kosmickrisp") => Some(vkprobe::probe_kosmickrisp),
            Some("-warm-renderer") => Some(vkprobe::warm_child),
            _ => None,
        };
        if let Some(run) = child {
            let ok = raw.get(2).is_some_and(|p| run(std::path::Path::new(p)));
            // A clean "no" has a status of its own: a crash, a panic or a signal isn't a verdict.
            return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::from(vkprobe::PROBE_FAILED) });
        }
    }
    let opts = args::parse(std::env::args().skip(1))?;
    // Recorded now, validated where a boot picks a renderer: `-help` and `-provision-renderer`
    // must work with a bad one.
    if let Some(dir) = &opts.renderer {
        emu_sdk::renderer::set_override(std::path::Path::new(dir));
    }
    let env = emu_avd::Env::from_env();

    if opts.help {
        print!("{}", args::USAGE);
        return Ok(ExitCode::SUCCESS);
    }
    if opts.version {
        println!("simee {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    if opts.list_avds {
        for name in env.list_avds() {
            println!("{name}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !opts.accel_check && !opts.webcam_list {
        drive::check()?;
    }
    if opts.webcam_list {
        print!("{}", args::webcam_list(&emu_vmm::pipe::camera::host_cameras()?));
        return Ok(ExitCode::SUCCESS);
    }
    if opts.list_images {
        provision::list_images(&env, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(api) = &opts.provision {
        provision::provision(&env, api, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(name) = &opts.provision_package {
        provision::provision_package(&env, name, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if opts.provision_renderer {
        provision::provision_renderer(&env, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(version) = &opts.provision_tracing {
        provision::provision_tracing(&env, version, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if opts.provision_dhu {
        provision::provision_dhu(&env, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(name) = &opts.create_avd {
        let sysdir = opts.sysdir.clone().context("-create-avd needs -sysdir system-images/<target>/<tag>/<abi>")?;
        create_avd(&env, name, &sysdir, &opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(name) = &opts.clone_avd {
        let golden = opts.from.as_deref().context("-clone-avd needs -from GOLDEN")?;
        let dir = env.clone_avd(golden, name)?;
        println!("cloned {golden} as {name} at {}", dir.display());
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(name) = &opts.delete_avd {
        env.delete_avd(name)?;
        println!("deleted {name}");
        return Ok(ExitCode::SUCCESS);
    }
    if opts.accel_check {
        let (ok, what) = accel_check(opts.accel);
        println!("accel:\n{}\n{what}\naccel", if ok { 0 } else { 1 });
        return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    let name = opts.avd.clone().context("no AVD given (use -avd NAME, or -list-avds)")?;
    // An override that can't work is an error, never a quiet other renderer.
    emu_sdk::renderer::check_env_override().map_err(anyhow::Error::msg)?;
    if opts.dry_run {
        return dry_run(&env, &name, &opts);
    }
    boot(&env, &name, &opts, signals, launched)
}

/// `-accel-check`: whether this host can boot a guest, and what runs it or what's missing (stock
/// prints the same `accel:` block).
#[cfg_attr(not(soft), allow(unused_variables))]
fn accel_check(accel: Option<bool>) -> (bool, String) {
    #[cfg(hv_hvf)]
    return match android_support(host_macos()) {
        Ok(off) => {
            let mut what = String::from("Hypervisor.framework (arm64) is usable");
            for why in off {
                what.push('\n');
                what.push_str(&why);
            }
            (true, what)
        }
        Err(why) => (false, why),
    };
    #[cfg(hv_kvm)]
    return match emu_kvm::open() {
        Ok(_) => (true, "KVM (version 12) is installed and usable.".into()),
        Err(e) => (false, e.to_string()),
    };
    #[cfg(soft)]
    return software::accel_check(accel);
    #[cfg(not(boots))]
    (false, format!("{NO_BOOT}{INTEL_MAC}"))
}

/// This host's macOS release (`SystemVersion.plist`), `None` off macOS.
#[cfg_attr(not(hv), allow(dead_code))]
fn host_macos() -> Option<sim_core::support::Version> {
    let text = std::fs::read_to_string(sim_core::support::SYSTEM_VERSION_PLIST).ok()?;
    sim_core::support::Version::from_system_version(&text).map(|(v, _)| v)
}

/// The support matrix's Android rows (`sim_core::support`, `simee doctor`) on macOS `macos`: an
/// error when no guest can boot here (below the floor), else why each optional feature is off.
#[cfg_attr(not(hv), allow(dead_code))]
fn android_support(macos: Option<sim_core::support::Version>) -> std::result::Result<Vec<String>, String> {
    use sim_core::support::{FLOORS, check};
    check("android", macos)?;
    Ok(FLOORS.iter().filter(|f| f.requires == Some("android")).filter_map(|f| check(f.id, macos).err()).collect())
}

/// `-avd NAME -dry-run`: prints the boot plan without booting (on any host), and fails if the
/// image is missing files the boot reads.
fn dry_run(env: &emu_avd::Env, name: &str, opts: &args::Opts) -> Result<ExitCode> {
    let avd = opts.load(env, name)?;
    instance::unmodified_image(&avd, opts)?;
    let renderer = if cfg!(boots) { instance::renderer(&avd) } else { None };
    #[cfg_attr(not(soft), allow(unused_mut))]
    let mut plan = instance::BootPlan::new(&avd, opts, renderer.clone());
    // Which board the boot would run on; where it would refuse (`-accel on` without KVM), so does this.
    #[cfg_attr(not(soft), allow(unused_mut))]
    let mut no_board = None::<String>;
    #[cfg(soft)]
    if let Some(board) = &mut plan.x86_board {
        match software::x86_board(opts.accel, instance::missing_in_qemu(&avd, opts)) {
            Ok((picked, needs)) => {
                *board = picked;
                if let Some(needs) = needs {
                    eprintln!("emu: note: this AVD can't boot here yet: {needs}");
                }
                // The boot keeps such a guest awake, or refuses the flag.
                match instance::kept_awake(&avd, opts, !matches!(picked, instance::X86Board::Qemu { .. })) {
                    Ok(None) => {}
                    Ok(Some(awake)) => {
                        plan = instance::BootPlan::new(&awake, opts, renderer);
                        plan.x86_board = Some(picked);
                    }
                    Err(why) => no_board = Some(why),
                }
            }
            Err(why) => no_board = Some(why),
        }
    }
    let (times, when) = instance::dry_run_timeouts(opts)?;
    plan.stretch_timeouts(times, when);
    print!("{plan}");
    if let Some(why) = &no_board {
        eprintln!("emu: {why}");
    }
    let missing = plan.missing();
    for path in &missing {
        eprintln!("emu: missing {}", path.display());
    }
    let unsupported = instance::unsupported(&avd).filter(|_| !instance::allow_old_images());
    if let Some(why) = &unsupported {
        eprintln!("emu: {why}");
    }
    // The boot itself would refuse the image, or a renderer that isn't the one asked for by name;
    // `-no-renderer` boots it short of the home screen.
    let no_gl = instance::no_gl_for(&avd)
        .filter(|_| !opts.no_renderer)
        .and_then(|no_gl| emu_avd::gpu::renderer_gap(true, Some(no_gl), avd.sdk_root.as_deref()))
        .or_else(|| instance::named_source_refusal(&avd, opts).filter(|_| cfg!(boots)));
    if let Some(why) = &no_gl {
        eprintln!("emu: {why}");
    }
    let boots = missing.is_empty() && unsupported.is_none() && no_gl.is_none() && no_board.is_none();
    Ok(if boots { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// What can boot a guest, for the hosts that can't.
#[cfg(not(boots))]
const NO_BOOT: &str = "simee needs Hypervisor.framework on an Apple silicon Mac, KVM on arm64 Linux, or x86_64 Linux (with KVM or without)";
/// Intel Macs build and run everything but the VMM: say why this one can't boot (#240).
#[cfg(all(not(boots), target_os = "macos"))]
const INTEL_MAC: &str = " (this Intel Mac is not supported yet: the hypervisor backend is Apple silicon only)";
#[cfg(all(not(boots), not(target_os = "macos")))]
const INTEL_MAC: &str = "";

#[cfg(not(boots))]
fn boot(_: &emu_avd::Env, name: &str, _: &args::Opts, _: std::sync::mpsc::Receiver<i32>, _: std::time::Instant) -> Result<ExitCode> {
    anyhow::bail!("cannot boot {name}: {NO_BOOT}{INTEL_MAC}")
}

/// Starts the stock gRPC service (#1336) when it was asked for, `-grpc <port>` or
/// `SIMEE_EMU_GRPC` (off otherwise, as stock), and returns its lines of the advertisement: empty
/// when it isn't running. A failure to start is said on stderr and doesn't end the boot.
#[cfg(boots)]
fn start_grpc(inst: &instance::Instance, opts: &args::Opts) -> String {
    let env = std::env::var(grpc::GRPC_VAR).ok();
    let started = match grpc::wanted(opts.grpc, env.as_deref()) {
        Ok(None) => return String::new(),
        Ok(Some(port)) => grpc::start(port, grpc_services(inst, opts)).map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    match started {
        Ok(server) => {
            if opts.verbose {
                eprintln!("emu: gRPC on 127.0.0.1:{}", server.port);
            }
            server.advertisement()
        }
        Err(e) => {
            eprintln!("emu: gRPC not started: {e}");
            String::new()
        }
    }
}

/// What the gRPC service reaches: the audio taps, and the unary methods' input devices, frame
/// store and run state.
#[cfg(boots)]
fn grpc_services(inst: &instance::Instance, opts: &args::Opts) -> grpc::Services {
    let plan = inst.plan(opts);
    let mut services = grpc::Services::new(
        inst.audio_tap.clone(),
        inst.audio_inject.clone(),
        std::sync::Arc::new(grpc_machine::Devices::new(inst.inputs.clone())),
        std::sync::Arc::new(grpc_machine::Display(inst.display.clone())),
        std::sync::Arc::new(grpc_machine::Machine { booted: inst.booted.clone() }),
    );
    let hypervisor_type = if cfg!(target_os = "macos") {
        4
    } else if cfg!(windows) {
        5
    } else {
        2
    };
    services.vm_config =
        emu_proto::grpc::controller::VmConfiguration { hypervisor_type, cpu_cores: plan.cpus, ram_size_bytes: plan.ram_bytes };
    let (w, h, dpi) = plan.screen;
    services.hardware_config = std::sync::Arc::new(vec![
        ("hw.lcd.width".into(), w.to_string()),
        ("hw.lcd.height".into(), h.to_string()),
        ("hw.lcd.density".into(), dpi.to_string()),
    ]);
    services
}

/// x86_64 AVDs on Linux, on KVM, on simee's own x86-64 CPU or in QEMU (`software`).
#[cfg(soft)]
fn boot(
    env: &emu_avd::Env,
    name: &str,
    opts: &args::Opts,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: std::time::Instant,
) -> Result<ExitCode> {
    software::boot(env, name, opts, signals, launched)
}

/// `-shell`: what is typed on stdin goes to the guest console until stdin ends. The terminal
/// stays as it is (line editing, and Ctrl-C stops the emulator, as stock's help says). `push`
/// waits while no console is attached or the guest hasn't read what it has, so this thread stops
/// reading and the rest stays in the pipe.
#[cfg(hv)]
fn shell_stdin(stdin: &mut impl std::io::Read, input: &emu_vmm::devices::pl011::ConsoleIn) {
    let mut buf = [0u8; 256];
    loop {
        match stdin.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => input.push(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Boots the AVD and runs it until the guest powers off or a signal arrives.
#[cfg(hv)]
fn boot(
    env: &emu_avd::Env,
    name: &str,
    opts: &args::Opts,
    signals: std::sync::mpsc::Receiver<i32>,
    launched: std::time::Instant,
) -> Result<ExitCode> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    if opts.verbose {
        // The launch timeline (docs/android.md "Launch and warm-boot breakdown"): each stage's
        // offset from `main`, and `main`'s time on the host's uptime clock, so a launcher that
        // read that clock before it spawned this process can add the exec and dyld time before it.
        emu_vmm::launch::timeline(launched);
        let since = u64::try_from(launched.elapsed().as_nanos()).unwrap_or(0);
        emu_vmm::launch::mark(&format!("main entered at host uptime {} ns", sim_hostclock::mono_ns().saturating_sub(since)));
    }
    // Before anything is created or started: refusing takes milliseconds, and the error is the
    // last line front ends show (`emu exited … before booting: <line>`).
    for off in android_support(host_macos()).map_err(anyhow::Error::msg)? {
        eprintln!("emu: {off}");
    }
    profile::hypervisor_boot(opts.profile.as_deref()).map_err(anyhow::Error::msg)?;
    let avd = opts.load(env, name)?;
    if let Some(why) = instance::wrong_arch(&avd) {
        anyhow::bail!(why);
    }
    if !instance::allow_old_images()
        && let Some(why) = instance::unsupported(&avd)
    {
        anyhow::bail!(why);
    }
    instance::refuse_without_renderer(&avd, opts)?;
    opts.warn_ignored();
    if opts.verbose {
        eprintln!("emu: {}", qos_profile_line(emu_hvf::host::farm_profile()));
    }

    let stop = Arc::new(AtomicBool::new(false));
    // A foldable, once there is one: it resets a size it forced before the guest stops.
    let foldable: Arc<std::sync::OnceLock<Arc<fold::Foldable>>> = Arc::default();
    let held = Arc::new(Held::default());
    limit_stops(&held, opts.verbose, std::convert::identity);
    {
        let stop = stop.clone();
        let foldable = foldable.clone();
        let held = held.clone();
        // Without it a SIGINT/SIGTERM would never stop the machine: fail the launch instead.
        let verbose = opts.verbose;
        std::thread::Builder::new().name("stop-watch".into()).spawn(move || {
            // As the console's `kill` stops it. Device threads blocked in native code (e.g. a
            // wedged renderer) can stall an orderly teardown; a second signal, or the limit,
            // doesn't let that keep the process alive.
            let stopping = || {
                if let Some(f) = foldable.get() {
                    f.release();
                }
                emu_vmm::request_stop(&stop);
            };
            let Some((sig, forced)) = on_signal::watch(&signals, SHUTDOWN_LIMIT, stopping, emu_vmm::writing_disks) else { return };
            if forced != on_signal::Forced::Overrun {
                eprintln!("emu: a second signal: exiting without finishing the shutdown");
                exit_forced(on_signal::exit_code(sig), &mut Forced(&held));
            }
            if emu_vmm::teardown_status().is_some_and(|(s, _)| exiting(&s)) {
                // The orderly exit is writing out its logs before its `_exit` (a bounded drain,
                // or a regular file's, which the forced exit's own drain waits behind): give it
                // that long rather than racing it with a spurious overrun.
                std::thread::sleep(instance::LOGCAT_DRAIN_LIMIT + EXIT_GRACE);
            }
            exit_overrun(SHUTDOWN_LIMIT, on_signal::exit_code(sig), None, &held, verbose);
        })?;
    }

    let avd = opts.load(env, name)?;
    emu_vmm::launch::mark("AVD config parsed");
    instance::ensure_adb_key();
    let inst = instance::Instance::prepare(&avd, opts, false)?;
    emu_vmm::launch::mark("instance prepared (ports, display, devices' state)");
    if let Some(spool) = &inst.logcat {
        let _ = held.logcat.set(spool.clone());
    }
    opts.camera_links(|k| avd.get(k).map(str::to_string))
        .into_iter()
        .for_each(|(f, s)| emu_vmm::pipe::camera::Cameras::global().link(f, s));
    {
        // An adb server finds emulators by scanning adb ports 5555..5585 (16 instances, unless
        // started with ADB_LOCAL_TRANSPORT_MAX_PORT), or by being told (`host:emulator:<port>`,
        // sent at boot). A server started later (adb kill-server, a reboot of adb) never hears
        // of an instance above 5585, so it's told again: while a server lists this instance, the
        // thread follows its device list and sleeps with no timer (#2722); once the server goes
        // away or drops it, it re-announces every few seconds until one lists it again.
        let (console_port, adb_port) = (inst.console_port, inst.adb_port);
        let _ = std::thread::Builder::new().name("adb-announce".into()).spawn(move || {
            emu_hvf::host::set_qos(emu_hvf::host::Qos::Utility);
            loop {
                adb_announce_turn(
                    || emu_vmm::pipe::adb::AdbService::follow_listing(console_port),
                    || std::thread::sleep(ADB_REANNOUNCE),
                    || emu_vmm::pipe::adb::AdbService::announce_port(adb_port),
                );
            }
        });
    }
    let fold = fold::for_avd(&avd, inst.sensors.clone(), inst.display.clone(), inst.console_port).map(Arc::new);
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
            audio_tee: console::audio_tee(&avd.dir, &inst.audio_tap),
            mic: std::sync::Arc::new(emu_vmm::audio::mic::Mic::new(inst.audio_inject.clone())),
            ble: inst.ble.clone(),
            fold: fold.clone(),
            balloon: inst.balloon.clone(),
            guest_ram_bytes: inst.plan(opts).ram_bytes,
            software_mode: false,
            rotation_unknown: instance::rotation_unknown(&avd),
            clock: inst.clock.clone(),
            profiler: inst.profiler.clone(),
            disk_waits: inst.disk_waits.clone(),
            profile_dir: emu_avd::private::private_state_dir(&avd.dir).ok(),
        },
    )?;
    emu_vmm::launch::mark("console listening");
    // `-report-console`: the bound port to the script that asked, before the guest starts; any
    // failure ends the launch, as stock's does.
    if let Some(spec) = &opts.report_console {
        report_console::report(spec, inst.console_port).map_err(anyhow::Error::msg)?;
    }
    let _advert_guard = AdvertGuard(&held);
    let grpc_lines = start_grpc(&inst, opts);
    *held.advert.lock().unwrap_or_else(|e| e.into_inner()) =
        console::Advertisement::write(&avd.name, &avd.dir, inst.console_port, inst.adb_port, inst.instance_id.as_deref(), &grpc_lines);
    // Live display + input for the desktop app (<avd>/simee/display.sock).
    let display = inst.display.clone().and_then(|d| display_server::start(&avd.dir, d, inst.inputs.clone(), stop.clone()));
    // On stdout: launchers watch for the first line and the `emulator-<port>` serial.
    println!("emu: {} on emulator-{} (adb port {})", avd.name, inst.console_port, inst.adb_port);
    let mut cfg = inst.machine_config(opts, launched)?;
    emu_vmm::launch::mark("boot plan built (disks, patches, command line)");
    fold::announce_at_boot(&mut cfg.on_guest_event, fold.as_ref());
    // The cheap checks passed (console port bound, the boot files exist) and `prepare` has set
    // the renderer's environment: bring the renderer up beside kernel load and VM setup. Nothing
    // fallible runs between here and `run`, which claims it (or, failing before the GPU, waits
    // for it to finish) before it returns.
    if let Some(gpu) = inst.gpu_spec(opts) {
        emu_vmm::start_renderer(gpu);
    }
    if let Some(input) = inst.console_in.clone() {
        let _ = std::thread::Builder::new().name("shell-stdin".into()).spawn(move || shell_stdin(&mut std::io::stdin().lock(), &input));
    }
    if opts.quit_after_boot.is_some() {
        let stopping = stop.clone();
        quit_after_boot::start(inst.booted.clone(), stop.clone(), move || emu_vmm::request_stop(&stopping))?;
    }
    let drive = drive::Drive::start(&avd.dir, {
        let stop = stop.clone();
        move || emu_vmm::request_stop(&stop)
    });
    let code = loop {
        let out = match emu_vmm::run(cfg, stop.clone()) {
            Ok(out) => out,
            // A boot that failed because its files went away.
            Err(e) => return Err(drive.lost().map_or(e, anyhow::Error::msg)),
        };
        // The machine is gone, so a first boot's disks are whole, booted or not.
        inst.new_disks.keep();
        let lost = drive.lost();
        if lost.is_some() {
            stop.store(true, Ordering::SeqCst);
        }
        if !matches!(out.reason, emu_vmm::StopReason::Reset) || stop.load(Ordering::SeqCst) {
            // Power-off, a signal, `kill` or a fault: write out what is queued and finish a WAV's sizes.
            inst.audio_tap.stop();
        }
        if opts.verbose {
            print_stopped(&out, inst.logcat.as_ref());
        }
        if !matches!(out.reason, emu_vmm::StopReason::Reset) || stop.load(Ordering::SeqCst) {
            // What runs from here to the exit: the logs flushed, the advertisement and display
            // socket removed (`exit_after_stop`; no static destructors).
            emu_vmm::teardown_step(Some(EXITING), opts.verbose);
        }
        if let Some(why) = lost {
            eprintln!("emu: {why}");
            break 1;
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
                cfg = inst.machine_config(opts, launched)?;
                fold::announce_at_boot(&mut cfg.on_guest_event, fold.as_ref());
            }
            emu_vmm::StopReason::Fault(msg) => {
                eprintln!("emu: guest fault: {msg}");
                break 1;
            }
            // `-quit-after-boot`'s code when it stopped it, else 130 or 143 when a signal did.
            _ => break quit_after_boot::code().unwrap_or_else(on_signal::stopped_code),
        }
    };
    exit_after_stop(code, &mut Shutdown { inst: &inst, held: &held, avd_dir: &avd.dir, display, verbose: opts.verbose })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Records the early steps in the order they ran.
    #[derive(Default)]
    struct Recorded(Vec<&'static str>);

    impl EarlySteps for Recorded {
        #[cfg(soft)]
        fn die_with_parent(&mut self, _: &str, _: &[String]) -> ExitCode {
            self.0.push("wrapper");
            ExitCode::FAILURE
        }

        fn enable_frame_trace(&mut self) {
            self.0.push("trace");
        }
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// The wrapper dispatch runs first and nothing after it: no trace writer (#3375).
    #[cfg(soft)]
    #[test]
    fn the_wrapper_is_dispatched_before_the_frame_trace_and_ends_the_process() {
        let mut steps = Recorded::default();
        let done = early_steps(&argv(&["emu", "__die-with-parent", "42", "--", "qemu", "-x"]), &mut steps);
        assert!(done.is_some());
        assert_eq!(steps.0, ["wrapper"]);
    }

    /// Any other command line goes on to the frame trace, the wrapper's name in another place
    /// included.
    #[test]
    fn other_command_lines_start_the_frame_trace_and_go_on() {
        for line in [&["emu", "-list-avds"][..], &["emu", "__die-with-parent", "42"], &["emu", "-avd", "__die-with-parent", "--"]] {
            let mut steps = Recorded::default();
            assert!(early_steps(&argv(line), &mut steps).is_none(), "{line:?}");
            assert_eq!(steps.0, ["trace"], "{line:?}");
        }
    }

    /// Software mode and the main loop share one turn (#2814): follow the server's list first, and
    /// announce only after the wait, so a listed instance has no timer.
    #[cfg(boots)]
    #[test]
    fn an_announce_turn_follows_before_it_waits_and_announces() {
        use std::cell::RefCell;
        let log = RefCell::new(Vec::new());
        adb_announce_turn(
            || {
                log.borrow_mut().push("follow");
                true
            },
            || log.borrow_mut().push("pause"),
            || log.borrow_mut().push("announce"),
        );
        assert_eq!(*log.borrow(), ["follow", "pause", "announce"]);
    }

    #[test]
    fn create_avd_refuses_a_missing_image_before_writing_anything() {
        let root = std::env::temp_dir().join(format!("emu-no-sdk-{}", std::process::id()));
        let env = emu_avd::Env { sdk_root: Some(root.clone()), avd_home: root.join("avd") };
        let err = require_image(&env, "small", "system-images/android-36/google_apis/arm64-v8a").expect_err("no image").to_string();
        assert!(err.contains("isn't installed") && err.contains("AVD 'small' was not created"), "{err}");
        assert!(err.contains("emu -provision 36 -tag google_apis -abi arm64-v8a"), "{err}");
        assert!(!root.join("avd").exists(), "nothing written");
    }

    #[test]
    fn startup_switches_are_on_unless_turned_off() {
        assert!(switch_on(None));
        assert!(switch_on(Some("1")));
        assert!(switch_on(Some("")));
        for off in ["0", "off", "false", " 0 "] {
            assert!(!switch_on(Some(off)), "{off}");
        }
    }

    /// Only `farm` picks the farm profile (#2721); unset, empty or `default` keeps one watched
    /// device's classes.
    #[test]
    fn the_farm_qos_profile_is_opt_in() {
        for farm in ["farm", "FARM", " farm "] {
            assert_eq!(farm_qos(Some(farm)), Ok(true), "{farm}");
        }
        for not in [None, Some(""), Some(" "), Some("default"), Some("Default")] {
            assert_eq!(farm_qos(not), Ok(false), "{not:?}");
        }
    }

    /// Another word keeps the default classes but says so, naming the variable, the value and
    /// what it takes, so a typo doesn't silently run a farm at the watched device's classes.
    #[test]
    fn an_unknown_qos_profile_keeps_the_default_and_says_so() {
        for typo in ["1", "interactive", "farms"] {
            let e = farm_qos(Some(typo)).expect_err(typo);
            assert!(e.contains(QOS_VAR) && e.contains(typo) && e.contains("farm") && e.contains("default"), "{e}");
        }
    }

    /// The `-verbose` line names the profile that runs and the variable that picks it.
    #[test]
    fn the_verbose_line_names_the_active_profile() {
        assert!(qos_profile_line(true).contains("farm") && qos_profile_line(true).contains(QOS_VAR));
        assert!(qos_profile_line(false).contains("default") && qos_profile_line(false).contains(QOS_VAR));
    }

    #[test]
    fn startup_refuses_below_the_android_floor_and_names_what_is_off() {
        use sim_core::support::Version;
        let e = android_support(Some(Version::new(14, 6, 1))).expect_err("below 15");
        assert!(e.contains("needs macOS 15") && e.contains("hv_gic_create") && e.contains("runs macOS 14.6.1"), "{e}");
        let off = android_support(Some(Version::new(15, 4, 0))).expect("15 boots");
        assert_eq!(off.len(), 1, "{off:?}");
        assert!(off[0].starts_with("4 KiB guest memory granule needs macOS 26"), "{}", off[0]);
        assert_eq!(android_support(Some(Version::new(26, 0, 0))), Ok(vec![]));
        assert_eq!(android_support(None), Ok(vec![]), "unknown: the hypervisor itself says");
        if cfg!(target_os = "macos") {
            assert!(host_macos().is_some_and(|v| v.major >= 11));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_open_file_limit_is_raised_toward_the_hard_limit_and_never_lowered() {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let was = getrlimit(Resource::Nofile);
        let hard = was.maximum.unwrap_or(u64::MAX);
        let want = hard.min(NOFILE_WANT);
        // From a low soft limit (macOS's default is 256; 1024 leaves the other tests room).
        let low = want.min(1024);
        setrlimit(Resource::Nofile, Rlimit { current: Some(low), maximum: was.maximum }).expect("lower");
        let raised = raise_nofile();
        let now = getrlimit(Resource::Nofile).current.unwrap_or(u64::MAX);
        setrlimit(Resource::Nofile, was).expect("restore");
        assert_eq!(raised, want);
        assert_eq!(now, want, "the process's limit, not only the return value");
        // Already higher (a shell's `ulimit -n`): left alone.
        let soft = was.current.unwrap_or(u64::MAX);
        if soft >= want {
            assert_eq!(raise_nofile(), soft);
        }
    }

    /// The order #829 asks for: the logs out first, then the files that tell tools an instance is
    /// running, then the exit, with the code the stop chose.
    #[test]
    fn a_stopped_machine_flushes_its_logs_removes_its_files_then_exits_with_its_code() {
        #[derive(Default)]
        struct Steps(Vec<String>);
        impl Exiting for Steps {
            fn flush_logs(&mut self) {
                self.0.push("flush logs".into());
            }
            fn remove_advertisement(&mut self) {
                self.0.push("remove advertisement".into());
            }
            fn remove_display_socket(&mut self) {
                self.0.push("remove display socket".into());
            }
            fn remove_audio_tee(&mut self) {
                self.0.push("remove audio tee".into());
            }
            fn exit(&mut self, code: i32) -> ! {
                self.0.push(format!("exit {code}"));
                // Unwinds without the panic hook's message.
                std::panic::resume_unwind(Box::new(code))
            }
        }
        for code in [0, 1, 130, 143] {
            let mut steps = Steps::default();
            let exited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exit_after_stop(code, &mut steps)));
            let got = exited.expect_err("it exits").downcast::<i32>().expect("the exit code");
            assert_eq!(*got, code);
            assert_eq!(
                steps.0,
                ["flush logs", "remove advertisement", "remove display socket", "remove audio tee", &format!("exit {code}")]
            );
        }
    }

    /// A forced exit (#933) writes the logs out and removes the advertisement before it exits,
    /// with the signal's code, as the orderly exit does first; the display socket is the main
    /// thread's.
    #[test]
    fn a_forced_exit_flushes_its_logs_and_removes_its_advertisement_before_exiting() {
        #[derive(Default)]
        struct Steps(Vec<String>);
        impl Exiting for Steps {
            fn flush_logs(&mut self) {
                self.0.push("flush logs".into());
            }
            fn remove_advertisement(&mut self) {
                self.0.push("remove advertisement".into());
            }
            fn remove_display_socket(&mut self) {
                self.0.push("remove display socket".into());
            }
            fn remove_audio_tee(&mut self) {
                self.0.push("remove audio tee".into());
            }
            fn exit(&mut self, code: i32) -> ! {
                self.0.push(format!("exit {code}"));
                std::panic::resume_unwind(Box::new(code))
            }
        }
        for code in [130, 143] {
            let mut steps = Steps::default();
            let exited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exit_forced(code, &mut steps)));
            assert_eq!(*exited.expect_err("it exits").downcast::<i32>().expect("the exit code"), code);
            assert_eq!(steps.0, ["flush logs", "remove advertisement", &format!("exit {code}")]);
        }
    }

    /// A `boot` that fails after writing the advertisement (#933's review: `machine_config` or
    /// `emu_vmm::run` returning an error) removes it on the way out, though the stop watcher
    /// still holds `Held`.
    #[cfg(boots)]
    #[test]
    fn an_early_return_removes_the_advertisement() {
        let dir = std::env::temp_dir().join(format!("emu-advert-guard-{}", std::process::id())).join("running");
        let ad = console::Advertisement::write_in(
            &dir,
            "Guard_AVD",
            std::path::Path::new("/avds/Guard_AVD.avd"),
            5706,
            "",
            Duration::from_secs(3600),
        );
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        assert!(path.exists(), "written");
        let held = std::sync::Arc::new(Held::with_advert(ad));
        let watcher = held.clone();
        let failed_boot = || -> anyhow::Result<()> {
            let _guard = AdvertGuard(&held);
            anyhow::bail!("the renderer didn't start")
        };
        assert!(failed_boot().is_err());
        assert!(!path.exists(), "removed while the stop watcher still holds Held");
        assert!(watcher.take_advert().is_none(), "taken, so a later exit can't remove it twice");
        let _ = std::fs::remove_dir_all(dir.parent().expect("root"));
    }

    /// The stop watcher's forced exit, on every target that boots (software mode's too, #967):
    /// logcat's queued tail reaches `-logcat-output`'s file and the advertisement is gone before
    /// the `_exit` (not called here: it would end the test process).
    #[cfg(boots)]
    #[test]
    fn the_stop_watchers_forced_steps_drain_logcat_and_remove_the_advertisement() {
        let root = std::env::temp_dir().join(format!("emu-forced-steps-{}", std::process::id()));
        let dir = root.join("running");
        let ad = console::Advertisement::write_in(
            &dir,
            "Forced_AVD",
            std::path::Path::new("/avds/Forced_AVD.avd"),
            5708,
            "",
            Duration::from_secs(3600),
        );
        let path = dir.join(format!("pid_{}.ini", std::process::id()));
        assert!(path.exists(), "written");
        let log = root.join("logcat.txt");
        let opts = args::Opts { logcat_output: Some(log.display().to_string()), ..args::Opts::default() };
        let spool = instance::logcat_sink(&opts, None).expect("sink").expect("a writer");
        let held = Held::with_advert(ad);
        let _ = held.logcat.set(spool.clone());
        let mut want = String::new();
        for i in 0..64 {
            let line = format!("11-29 09:58:57.210   642   680 I Tag: line {i}\n");
            spool.send(line.as_bytes());
            want.push_str(&line);
        }
        let mut forced = Forced(&held);
        forced.flush_logs();
        forced.remove_advertisement();
        assert_eq!(std::fs::read_to_string(&log).expect("read"), want);
        assert!(!path.exists(), "removed by the forced exit");
        assert!(held.take_advert().is_none(), "taken, so the orderly exit can't remove it twice");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_overrun_stop_names_its_step_and_keeps_the_exit_counts() {
        let line = overrun_line(SHUTDOWN_LIMIT, Some(("releasing virtio-gpu".into(), Duration::from_millis(4200))));
        assert_eq!(line, "shutdown took over 5 s (releasing virtio-gpu, for 4.2 s); exiting");
        assert!(overrun_line(SHUTDOWN_LIMIT, None).contains("had not started tearing down"));
        let exits = vec![vec![("mmio_read", 3), ("wfi", 0), ("canceled", 1)], vec![("mmio_read", 0)]];
        assert_eq!(exit_lines(&exits), ["  vcpu0: mmio_read=3 canceled=1", "  vcpu1: "]);
    }

    /// Without a signal an overrun is still a failure: `golden` takes a 0 for a disk that is complete.
    #[test]
    fn an_overrun_stop_exits_with_its_signals_code_or_1() {
        assert_eq!([0, 130, 143].map(overrun_code), [1, 130, 143]);
    }

    /// The stop watcher gives the orderly exit its grace in any of its steps (#838), and only in
    /// those.
    #[test]
    fn the_orderly_exits_steps_are_named_as_its_own() {
        assert!(exiting(EXITING));
        assert!(exiting(&format!("{EXITING}: flushing the logs")));
        assert!(exiting(&format!("{EXITING}: removing the display socket")));
        assert!(!exiting(&format!("{EXITING}s")));
        assert!(!exiting("releasing virtio-gpu"));
        assert!(!exiting("dropping the machine's remaining state"));
    }
}
