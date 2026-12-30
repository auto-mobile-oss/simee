//! The Android backend, client side. Android devices are AVDs (the SDK's own format, read by
//! `emu-avd`) run by the `emu` emulator binary, one process per device: Hypervisor.framework
//! allows one VM per process, and a crashed guest can't take the window or the API server down.
//!
//! This crate starts and stops `emu`, and drives a running instance the way any tool can: over
//! its console port (the stock text protocol `adb emu` speaks) and its display socket
//! (`sim_core::stream`). It has no FFI, so it builds and is tested on every host.
//!
//! An AVD's name is its identifier (the `udid` of its [`DeviceInfo`]): AVD names are unique within
//! an AVD home, and Android has no other stable id for a device that isn't running.

pub mod a11y;
pub mod adb;
pub mod apps;
pub mod audio;
mod ble;
pub mod certs;
mod clock;
/// The clock hook, for tests of crates above this one (`clock::jump_when`).
#[cfg(all(feature = "testing", unix))]
pub use clock::{Jump, LIMIT, Scope, jump_when};
pub mod compat;
pub mod compose_inspector;
pub mod compose_trace;
pub mod console;
pub mod controls;
pub mod ctrlproxy;
pub mod ctrlproxy_apk;
pub mod dhu;
pub mod display;
pub mod files;
pub mod foreground;
pub mod forward;
pub mod grpc_audio;
pub mod guest_clock;
pub mod host;
pub mod inspect;
pub mod install;
pub mod jdk;
pub mod keystore;
pub mod listing;
pub mod logcat;
pub mod loss;
pub mod malloc_debug;
pub mod mem;
pub mod mem_wedge;
pub mod method_trace;
pub mod net;
pub mod notify;
pub mod perfetto;
pub mod physical;
pub mod procs;
pub mod profile;
pub mod settings;
pub mod settings_agent;
pub mod settle;
pub mod state;
/// A device's display socket serving a screen a test controls: unix only.
#[cfg(all(unix, any(test, feature = "synthetic-display")))]
pub mod synthetic_display;
pub mod tasks;
/// A fake emulator and adb for tests (a Unix socket per device and `/bin/sh` scripts): unix only.
#[cfg(all(unix, any(test, feature = "testing")))]
pub mod testing;
pub mod ui;
pub mod users;
pub mod vm_profile;
pub mod wear;
pub mod wear_debug;
pub mod wear_direct;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// An AVD's config and image (`Device::avd`).
pub use emu_avd::Avd;
/// The SDK and AVD home an [`Android`] works over (`Android::env`).
pub use emu_avd::Env;
/// A running emulator's advertisement (`Device::running`).
pub use emu_avd::Running as RunningInstance;
/// AVD export and import results ([`Android::export_avd`], [`Android::import_avd`]).
pub use emu_avd::bundle;
/// An AVD's simee state directory, `<avd>/simee`.
pub use emu_avd::state_dir;
use emu_avd::{NewAvd, Running};
use emu_proto::vhal;
use sim_core::boot_watch::Undo;
use sim_core::device::{DeviceInfo, DeviceState, DeviceTypeInfo, Runner, RuntimeInfo, Selection, select};
use sim_core::form_factor::{FormFactor, InputMethod, Kind, Profile, android_profile};
use sim_core::frame::Frame;
use sim_core::gesture::{Phase, Sample, pace, pace_samples};
use sim_core::hid::{Button, Direction, KEY_LEFT_SHIFT, KeyEvent, KeyStroke, keystroke, linux_keycode};
use sim_core::paste::{self, Run};
use sim_core::platform::{AndroidOs, Platform, SubPlatform};
use sim_core::rotation::Rotation;
use sim_core::screenshot::Shape;
use sim_core::stream::Input;
use sim_core::textedit::{self, ClearOutcome, Extent, TypeMode};
use sim_core::xr::XrCommand;

/// Above this many AVDs, `booted` with a simee device running looks at the AVDs the
/// advertisements and the host's qemu processes name ([`Android::booted_among_advertised`]): at
/// or below it, reading every AVD's lock is cheaper than the process pass (`booted_paths_bench`,
/// docs/android.md "Performance notes"). Linux VM: about 12 µs per lock against about 1.9 ms
/// for 112 processes.
#[cfg(not(target_os = "macos"))]
const BOOTED_ADVERTISED_MIN_AVDS: usize = 100;
/// macOS reads each process's command line with its own `sysctl`: on an M3 Max with about 1,100
/// processes the pass costs about 4.2 ms against 13 to 20 µs per lock, so it pays from about 215
/// to 330 AVDs.
#[cfg(target_os = "macos")]
const BOOTED_ADVERTISED_MIN_AVDS: usize = 250;

/// The Android backend over one SDK and AVD home.
#[derive(Clone, Debug)]
pub struct Android {
    pub env: Env,
    /// Where running emulators advertise themselves (default: [`emu_avd::running_dir`]).
    pub running_dir: Option<PathBuf>,
    /// The X server a headless head unit uses, in place of the default (`Xvfb` from the `PATH`).
    pub xserver: Option<dhu::Xserver>,
    /// Stock emulators found by earlier lookups, so a listing asks the host only about new ones.
    stock: std::sync::Arc<listing::StockCache>,
    /// The settings agent's dex to push (`settings_agent`), in place of the one built and cached
    /// on this host.
    pub settings_agent_dex: Option<PathBuf>,
    /// The pause between two of `settle`'s probes, in place of a second. A test's fake guest moves
    /// its uptime on per probe, so its probes needn't be a second apart.
    pub settle_every: Option<Duration>,
    /// The deadlines of the adb this hands out ([`Device::adb`], [`Device::adb_stock`]); production
    /// keeps the defaults, a test shortens the waits it would otherwise sit through.
    pub adb_deadlines: apps::Deadlines,
    /// Where lost devices' incidents are kept, in place of `incidents` in simee's state directory.
    pub incident_dir: Option<PathBuf>,
}

impl Default for Android {
    fn default() -> Self {
        Self::from_env()
    }
}

/// How long `type_text` waits for the guest to take the text to paste before pressing Paste.
const CLIP_WAIT: Duration = Duration::from_secs(2);
/// How often that wait asks emu.
const CLIP_POLL: Duration = Duration::from_millis(20);
/// The default wait between the last paste and putting the old clipboard back. The guest gives the
/// host no sign that the app read the clip, so this is a guess: raise it for a slow app.
pub const PASTE_SETTLE: Duration = Duration::from_millis(500);

/// How long a launched emulator that didn't boot gets to quit after SIGINT before SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// The same for one whose boot was canceled: its call answers within a few seconds (#6042).
const CANCEL_GRACE: Duration = Duration::from_secs(4);

/// In the error of a canceled boot that couldn't stop its emulator.
pub const MAY_STILL_RUN: &str = "may still be running";

/// How [`stop_child`] asks a child to stop before the backstop kills it.
#[derive(Debug, PartialEq, Eq)]
enum StopRequest {
    /// SIGINT, as `kill -INT <pid>`: emu shuts down in order (unix).
    Interrupt,
    /// The console's `kill` command on this port: emu shuts down in order (Windows, where there
    /// is no SIGINT to send another process; emu advertises its console port once it is up).
    Console(u16),
    /// Ctrl+Break to the child's console process group, which it was started as the root of
    /// (`hostfs::own_console_group`): emu's control handler turns it into SIGINT (Windows,
    /// before the child advertised a console).
    CtrlBreak(u32),
}

/// What asks a child to stop on `os`, given the console port it advertised, if any.
fn stop_request(os: sim_core::exe::Os, console: Option<u16>, pid: u32) -> StopRequest {
    match (os, console) {
        (sim_core::exe::Os::Unix, _) => StopRequest::Interrupt,
        (sim_core::exe::Os::Windows, Some(port)) => StopRequest::Console(port),
        (sim_core::exe::Os::Windows, None) => StopRequest::CtrlBreak(pid),
    }
}

/// Stops a child this crate started: asks it to quit ([`stop_request`]: SIGINT on unix, the
/// console's `kill` on Windows when `console` names its port), waits up to `grace` for it to
/// exit, then kills it (SIGKILL, `TerminateProcess` on Windows); reaped either way.
fn stop_child(child: &mut std::process::Child, grace: Duration, console: Option<u16>) -> Result<(), String> {
    if ask_to_stop(child, grace, console)? {
        return Ok(());
    }
    child.kill().map_err(|e| e.to_string())?;
    child.wait().map(|_| ()).map_err(|e| e.to_string())
}

/// [`stop_child`] but for the kill: whether the child quit within `grace`.
fn ask_to_stop(child: &mut std::process::Child, grace: Duration, console: Option<u16>) -> Result<bool, String> {
    if child.try_wait().map_err(|e| e.to_string())?.is_some() {
        return Ok(true);
    }
    // The grace starts before the ask: a console that accepts and then hangs spends it, rather
    // than adding its own timeouts in front of it.
    let start = Instant::now();
    let asked = match stop_request(sim_core::exe::Os::HOST, console, child.id()) {
        StopRequest::Interrupt => {
            let _ = Command::new("kill").args(["-INT", &child.id().to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            true
        }
        // `kill` closes the session after its reply, so the reply may be cut short.
        StopRequest::Console(port) => {
            let _ = console::send(port, &["kill".into()]);
            true
        }
        StopRequest::CtrlBreak(pid) => ctrl_break(pid),
    };
    let deadline = start + if asked { grace } else { Duration::ZERO };
    while Instant::now() < deadline {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(true);
        }
        sleep(Duration::from_millis(50));
    }
    Ok(false)
}

/// Waits for an emulator this process started and booted, on a thread of its own, so it is reaped
/// the moment it exits (#1462). Unreaped, it stays a zombie of a long-lived caller (the desktop,
/// `simee serve`), which signal 0 still finds: a shutdown waited out its whole 15 s for a process
/// that had exited at once, then said it was still running. An exit simee didn't ask for is
/// reported as a loss (#2469).
fn reap_when_done(mut child: std::process::Child, watch: loss::Watch) {
    let spawned = std::thread::Builder::new().name("simee-emu-reaper".into()).spawn(move || {
        let status = child.wait().ok();
        watch.exited(child.id(), status);
    });
    // No thread: the child is dropped unreaped, as before.
    drop(spawned);
}

/// How often a shutdown checks whether the emulator has gone.
const SHUTDOWN_POLL: Duration = Duration::from_millis(25);

/// Ends a connection from any thread: shuts the socket and wakes whoever is blocked reading it, through
/// this clone or another. On unix `shutdown` does both; on Windows it leaves a blocked read waiting
/// until the peer closes (#5045).
pub(crate) fn end_connection(sock: &std::net::TcpStream) {
    let _ = sock.shutdown(std::net::Shutdown::Both);
    // Fails when nothing was waiting. After the shutdown, so a read that starts now ends at once.
    #[cfg(windows)]
    let _ = sim_winpipe::cancel_socket_io(std::os::windows::io::AsSocket::as_socket(sock));
}

/// Sends Ctrl+Break to the process group `pid` roots; whether it was sent. Only Windows has one.
fn ctrl_break(pid: u32) -> bool {
    #[cfg(windows)]
    return sim_winpipe::ctrl_break(pid).is_ok();
    #[cfg(not(windows))]
    return {
        let _ = pid;
        false
    };
}

/// A running emulator answers its console within this long of advertising itself.
const CONSOLE_GRACE: Duration = Duration::from_secs(5);

/// How often a boot wait looks at the child and the log.
const BOOT_POLL: Duration = Duration::from_millis(50);
/// How often adb is asked while the log hasn't said the guest booted (emulators that never say).
const ADB_FALLBACK: Duration = Duration::from_secs(1);
/// How often adb is asked when it's the only signal, or after the log said boot completed but
/// adb didn't confirm yet.
const ADB_RETRY: Duration = Duration::from_millis(250);

/// Follows a log file from a start offset for emu's `emu: boot completed` line, reading only
/// what was appended since the last look.
struct LogTail {
    path: PathBuf,
    offset: u64,
    /// The unfinished last line of what has been read.
    partial: Vec<u8>,
}

impl LogTail {
    fn new(path: &Path) -> Self {
        LogTail { path: path.to_owned(), offset: 0, partial: Vec::new() }
    }

    /// Reads what's new; whether a complete line announced boot completion.
    fn saw_boot(&mut self) -> bool {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(&self.path) else { return false };
        let mut new = Vec::new();
        if f.seek(SeekFrom::Start(self.offset)).and_then(|_| f.read_to_end(&mut new)).is_err() || new.is_empty() {
            return false;
        }
        self.offset += new.len() as u64;
        self.partial.extend_from_slice(&new);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else { return false };
        let done: Vec<u8> = self.partial.drain(..=end).collect();
        // Anywhere in a line: the renderer writes to the same log, and half a line of its own can come first.
        String::from_utf8_lossy(&done).contains("emu: boot completed in ")
    }
}

/// Whether `log` was written by the run that advertised itself in `ad`: written at or after the
/// advertisement. A log left by an earlier run, or one that can't be dated, is not.
fn log_is_of_run(log: &Path, ad: &Path) -> bool {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    matches!((mtime(log), mtime(ad)), (Some(l), Some(a)) if l >= a)
}

/// The readiness step a boot was still waiting on when it timed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BootStep {
    /// emu has not advertised a console yet: no renderer, or the guest is not drawing.
    NoConsole,
    /// emu is up but adb does not report `sys.boot_completed` yet.
    Adb,
    /// emu printed `boot completed` but the confirming check did not pass.
    Settle,
}

/// How long a boot waits when the caller gives no timeout: [`SOFTWARE_BOOT_TIMEOUT`] in software
/// mode, [`BOOT_TIMEOUT`] otherwise.
pub fn default_boot_timeout(software: bool) -> Duration {
    if software { SOFTWARE_BOOT_TIMEOUT } else { BOOT_TIMEOUT }
}

/// The default boot wait (API, MCP and CLI).
pub const BOOT_TIMEOUT: Duration = Duration::from_secs(300);
/// The default boot wait in software mode: a first boot on 4 vCPUs took 454 s (docs/benchmarks.md).
pub const SOFTWARE_BOOT_TIMEOUT: Duration = Duration::from_secs(900);

/// Whether a guest on this host runs in software mode: an x86_64 Linux host where emu finds no
/// usable `/dev/kvm` (`emu`'s first test), so simee's own x86-64 CPU runs the guest.
pub fn software_mode() -> bool {
    software_mode_on(std::env::consts::OS, std::env::consts::ARCH, kvm_usable)
}

/// [`software_mode`] of an `emu` started with `flags`: also where they, or the project file they name (#6174), turn KVM off.
pub fn software_mode_with(flags: &[String]) -> bool {
    software_mode() || (sim_core::host_class::HostClass::HOST == PINNABLE_CPU && own_cpu_asked(flags, |var| std::env::var(var).ok()))
}

/// The one class of host with a CPU of simee's own beside KVM.
const PINNABLE_CPU: sim_core::host_class::HostClass = sim_core::host_class::HostClass::LinuxX86_64;

/// Whether `flags` ask for simee's own CPU on a host of class [`PINNABLE_CPU`], as emu reads them: a flag, else a variable, which
/// the pin gives way to, else the pin.
fn own_cpu_asked(flags: &[String], env: impl Fn(&str) -> Option<String>) -> bool {
    use sim_core::relaunch::flag_value;
    if flags.iter().any(|f| f == "-no-accel") {
        return true;
    }
    if let Some(accel) = flag_value(flags, "accel") {
        return accel == "off";
    }
    if emu_avd::recommend::decided_by("accel", env).is_some() {
        return false;
    }
    let pinned = flag_value(flags, "project-file").and_then(|f| sim_core::android_pins::read(Path::new(f), PINNABLE_CPU).ok().flatten());
    pinned.is_some_and(|p| p.pins.accel.as_deref() == Some("off"))
}

/// Whether `/dev/kvm` opens for read and write. `emu` goes on to make a VM (it can still fall back to software
/// mode when that fails); this client never links the VMM, so it only probes the device node.
fn kvm_usable() -> bool {
    std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok()
}

/// [`software_mode`] for host `os`/`arch`, with `kvm` asked only where software mode exists.
fn software_mode_on(os: &str, arch: &str, kvm: impl FnOnce() -> bool) -> bool {
    os == "linux" && arch == "x86_64" && !kvm()
}

/// The error for a boot that reached its deadline: what it was still waiting for, the log's path
/// and last lines, any renderer notice or `emu: error:` line the log holds, and how to raise the timeout.
/// The error for a boot that reached its deadline, knowing whether the host runs software mode: its hint then names
/// [`SOFTWARE_BOOT_TIMEOUT`] (twice a short wait is still short), else twice the failed wait.
fn boot_timeout_message(
    name: &str,
    timeout: Duration,
    note: &str,
    log_path: &Path,
    log: &str,
    pending: BootStep,
    software: bool,
) -> String {
    let waiting = match pending {
        BootStep::NoConsole => "emu to advertise a console (it had not come up)",
        BootStep::Adb => "adb `sys.boot_completed`",
        BootStep::Settle => "the final readiness check after `emu: boot completed`",
    };
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(4)..];
    let notice = lines.iter().rev().find(|l| l.starts_with("emu: error:") || (l.starts_with("emu: no ") && l.contains("renderer")));
    let mut msg = format!("{name} did not finish booting within {}s{note}; still waiting for {waiting}", timeout.as_secs());
    msg.push_str(&format!(" (log: {})", log_path.display()));
    if let Some(n) = notice {
        msg.push_str(&format!("\n  {n}"));
    }
    for l in tail.iter().filter(|l| Some(*l) != notice.copied().as_ref()) {
        msg.push_str(&format!("\n  {l}"));
    }
    if notice.is_none() && !lines.is_empty() {
        msg.push_str(&format!(
            "\na slow first boot can need more time: try `--timeout {0}` (CLI) or `timeout_s: {0}` (API, MCP)",
            if software { (timeout.as_secs() * 2).max(SOFTWARE_BOOT_TIMEOUT.as_secs()) } else { timeout.as_secs() * 2 }
        ));
    }
    msg
}

/// The hardware a new AVD can follow, as device types in the iOS backend's shape: simee's phone
/// and tablet (no SDK definition: its own small screens, which boot faster), the foldables
/// ([`sim_core::fold::devices`]), and the SDK definitions emu writes for the other form factors
/// (`emu_avd::sdk_device`: Wear OS, TV, Automotive, the XR headset and the AI glasses). The
/// identifier is the definition's `hw.device.name` (`pixel_fold`), or the form factor where there
/// is none (`phone`); `create` takes the form factor, and a foldable's identifier as `device`. The
/// XR pair is chosen by the system image (`ai-glasses` images get the glasses). The scale is the
/// density over 160 dpi.
pub fn device_types() -> Vec<DeviceTypeInfo> {
    use emu_avd::sdk_device as sdk;
    use sim_core::form_factor::{ANDROID_GLASSES_SCREEN, Density};
    let kind = |form_factor: FormFactor| Kind::new(Platform::Android, form_factor).expect("every form factor is an Android one");
    let entry = |form_factor: FormFactor, id: &str, name: &str, model: &str, (width, height, dpi): (u32, u32, u32)| DeviceTypeInfo {
        identifier: id.to_owned(),
        name: name.to_owned(),
        model: model.to_owned(),
        product_family: kind(form_factor).sub_platform.label().to_owned(),
        screen_width: f64::from(width),
        screen_height: f64::from(height),
        screen_scale: f64::from(dpi) / 160.0,
        platform: Platform::Android,
        form_factor: Some(form_factor),
    };
    // The reference profile's screen (Android's are all in dpi).
    let screen = |form_factor: FormFactor| {
        let p = kind(form_factor).profile();
        let dpi = match p.density {
            Density::Dpi(d) => d,
            Density::Scale(s) => s * 160,
        };
        (p.width, p.height, dpi)
    };
    let defined =
        |form_factor: FormFactor, device: &sdk::SdkDevice, name: &str| entry(form_factor, device.id, name, device.id, screen(form_factor));
    let mut out = vec![
        entry(FormFactor::Phone, "phone", "Phone", "", screen(FormFactor::Phone)),
        entry(FormFactor::Tablet, "tablet", "Tablet", "", screen(FormFactor::Tablet)),
    ];
    out.extend(sim_core::fold::devices().iter().map(|d| entry(FormFactor::Foldable, d.id, d.name, d.id, d.lcd)));
    out.extend([
        defined(FormFactor::Watch, &sdk::WEAR_LARGE_ROUND, "Wear OS Large Round"),
        defined(FormFactor::Tv, &sdk::TV_1080P, "Television (1080p)"),
        defined(FormFactor::Auto, &sdk::AUTOMOTIVE_1024P_LANDSCAPE, "Automotive (1024p landscape)"),
        defined(FormFactor::Vision, &sdk::XR_HEADSET, "XR Headset"),
        entry(FormFactor::Vision, sdk::AI_GLASSES.id, "AI Glasses", sdk::AI_GLASSES.id, ANDROID_GLASSES_SCREEN),
    ]);
    out
}

/// How long an emulator may take to go, not counting its disks.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(15);
/// How long a shutdown waits for the guest to write out what it holds in memory ([`Android::sync_guest`]).
pub const SYNC_WAIT: Duration = Duration::from_secs(5);
/// How long it may write its disks out: a stop on a slow drive took 23 s with 400 MB to write (#5616).
const WRITE_OUT_WAIT: Duration = Duration::from_secs(600);

/// Waits until `alive` ends: `limit`, plus up to `write_limit` in which it is `writing` its disks out. The
/// error's end when it doesn't.
fn wait_stopped(
    limit: Duration,
    write_limit: Duration,
    poll: Duration,
    alive: impl Fn() -> bool,
    writing: impl Fn() -> bool,
) -> Result<(), &'static str> {
    let (mut left, mut write_left) = (limit, write_limit);
    while alive() {
        let started = Instant::now();
        let writes = writing();
        let budget = if writes { &mut write_left } else { &mut left };
        if budget.is_zero() {
            return Err(if writes { ": it is still writing its disks out and stops when that is done" } else { "" });
        }
        sleep(poll);
        *budget = budget.saturating_sub(started.elapsed());
    }
    Ok(())
}

/// `Ok` for a directory that can be listed and for one that isn't there.
fn readable_or_absent(dir: &Path) -> std::io::Result<()> {
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Android {
    /// The SDK and AVD home from the environment, resolved like the SDK tools do.
    pub fn from_env() -> Self {
        Android::new(Env::from_env())
    }

    pub fn new(env: Env) -> Self {
        Android::with_stock(env, listing::shared())
    }

    /// [`Android::new`] sharing `stock`, the stock-emulator lookups' memory, with whoever else
    /// holds it (every `Android` of [`Android::new`] shares the process's one).
    pub fn with_stock(env: Env, stock: std::sync::Arc<listing::StockCache>) -> Self {
        Android {
            env,
            running_dir: emu_avd::running_dir(),
            xserver: None,
            stock,
            settings_agent_dex: None,
            settle_every: None,
            adb_deadlines: apps::Deadlines::default(),
            incident_dir: None,
        }
    }

    /// [`Android::new`] asking `host` about processes instead of the kernel.
    pub fn with_host(env: Env, host: std::sync::Arc<dyn listing::Host>) -> Self {
        Android {
            env,
            running_dir: emu_avd::running_dir(),
            xserver: None,
            stock: std::sync::Arc::new(listing::StockCache::new(host)),
            settings_agent_dex: None,
            settle_every: None,
            adb_deadlines: apps::Deadlines::default(),
            incident_dir: None,
        }
    }

    /// Every running emulator: simee's (their advertisements), then the stock emulator's
    /// ([`StockCache::instances`](listing::StockCache::instances): its own advertisement, checked,
    /// else its locks) for AVDs simee doesn't run.
    fn running(&self) -> Vec<Running> {
        self.running_among(&self.listed())
    }

    /// The command line the running instance `r` was started with, its program first, and where it
    /// was read: its advertisement's `cmdline` (emu writes one; stock 37.x does with gRPC on), else
    /// the process's own as the host lists it (words split at spaces); `None` when neither says.
    pub fn instance_command_line(&self, r: &Running) -> Option<(Vec<String>, sim_core::relaunch::Source)> {
        use sim_core::relaunch::Source;
        let advertised = self
            .running_dir
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(format!("pid_{}.ini", r.pid))).ok())
            .and_then(|text| emu_avd::parse_ini(&text).get("cmdline").map(|v| sim_core::relaunch::parse_cmdline(v)))
            .filter(|words| !words.is_empty());
        advertised.map(|w| (w, Source::Advertised)).or_else(|| {
            let words: Vec<String> = self.stock.host_args(r.pid)?.split_whitespace().map(String::from).collect();
            (!words.is_empty()).then_some((words, Source::ProcessTable))
        })
    }

    /// The display socket's input version the running instance `r` advertises
    /// ([`sim_core::stream::ADVERTISED_INPUT_KEY`]): 1 when it says none (an emu that predates
    /// `touches`, or the stock emulator).
    pub fn display_input_version(&self, r: &Running) -> u32 {
        let text = self.running_dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join(format!("pid_{}.ini", r.pid))).ok());
        let kv = text.as_deref().map(emu_avd::parse_ini);
        sim_core::stream::advertised_input_version(
            kv.as_ref().and_then(|kv| kv.get(sim_core::stream::ADVERTISED_INPUT_KEY)).map(String::as_str),
        )
    }

    /// The project file whose pinned settings the running instance `r` advertises it was started with (#6174).
    pub fn pinned_in(&self, r: &Running) -> Option<String> {
        let text = std::fs::read_to_string(self.running_dir.as_ref()?.join(format!("pid_{}.ini", r.pid))).ok()?;
        emu_avd::parse_ini(&text).remove(sim_core::android_pins::ADVERTISED_KEY)
    }

    /// Every AVD with its directory resolved once ([`Env::content_dir`], `None` where its pointer
    /// can't be read), for a listing to look at each AVD's lock and config without resolving it
    /// twice.
    fn listed(&self) -> Vec<(String, Option<PathBuf>)> {
        self.env
            .list_avds()
            .into_iter()
            .map(|name| {
                let dir = self.env.content_dir(&name).ok();
                (name, dir)
            })
            .collect()
    }

    /// [`Android::running`] for the AVDs `avds` ([`Android::listed`]).
    fn running_among(&self, avds: &[(String, Option<PathBuf>)]) -> Vec<Running> {
        self.running_among_advertised(avds, self.advertised())
    }

    /// [`Android::running_among`] given the advertisements already read.
    fn running_among_advertised(&self, avds: &[(String, Option<PathBuf>)], advertised: Vec<Running>) -> Vec<Running> {
        let stock = self.stock.instances(avds.iter().filter_map(|(n, d)| Some((n.as_str(), d.as_deref()?))), &advertised);
        let mut all: Vec<Running> = advertised.into_iter().filter(|r| r.simee).collect();
        all.extend(stock);
        all
    }

    /// Every live advertisement in the discovery directory: simee's `emu`, and stock 37.x run with
    /// gRPC, whose ones are only checked candidates for [`listing::StockCache`] (#927).
    fn advertised(&self) -> Vec<Running> {
        self.running_dir.as_deref().map(emu_avd::running_instances_in).unwrap_or_default()
    }

    /// The emulator running AVD `name` alone (simee's, else the stock one's): reads that AVD's
    /// lock only, not every AVD's, which is what a call on one device needs.
    fn running_of(&self, name: &str) -> Option<Running> {
        let advertised = self.advertised();
        match advertised.iter().find(|r| r.simee && r.avd_name == name) {
            Some(r) => Some(r.clone()),
            None => self.stock.instance(&self.env, name, &advertised),
        }
    }

    /// What a boot of AVD `name` waits for, for a caller that says so while it waits; `None` when there is
    /// no such AVD. Reads files only.
    pub fn boot_waits_for(&self, name: &str) -> Option<String> {
        if let Some(r) = self.running_of(name) {
            return Some(format!("Android to finish booting ({}, `sys.boot_completed`)", r.serial()));
        }
        self.env.avd_home.join(format!("{name}.avd")).is_dir().then(|| "its emulator to start".to_owned())
    }

    /// How much of AVD `name`'s guest RAM the host holds resident, as its emu measures it over
    /// its own mapping (console `memory resident`); `None` when it isn't running under simee's
    /// emu, the emu predates the command, or the host can't say (#1004). One console round trip.
    pub fn guest_ram_resident(&self, name: &str) -> Option<u64> {
        let r = self.running_of(name).filter(|r| r.simee)?;
        let lines = console::send(r.console_port, &["memory resident".to_owned()]).ok()?;
        emu_proto::memory::parse_resident_line(lines.first()?)
    }

    /// Each running emulator's AVD name (a device's UDID) and adb serial, for a caller that scopes
    /// a list to the serials it names.
    pub fn running_serials(&self) -> Vec<(String, String)> {
        self.running().iter().map(|r| (r.avd_name.clone(), r.serial())).collect()
    }

    /// The AVD an adb serial (`emulator-<port>`) names: `None` when `query` isn't a serial or is
    /// an AVD's own name (a name wins over a serial), an error listing the running serials when no
    /// instance has that port ([`sim_core::device::resolve_serial`]).
    pub fn avd_of_serial(&self, query: &str) -> Option<Result<String, String>> {
        if !sim_core::device::is_emulator_serial(query) || self.env.has_avd(query) {
            return None;
        }
        sim_core::device::resolve_serial(&self.running_serials(), query)
    }

    /// Every AVD, labeled with its form factor; running ones (simee or stock) are `Booted`.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.listed_devices().into_iter().map(|d| d.info).collect()
    }

    /// [`Android::devices`] with each one's AVD: every AVD resolved and described once, for a
    /// listing that reads more of each than its `DeviceInfo` (its state directory).
    pub fn listed_devices(&self) -> Vec<Device> {
        let avds = self.listed();
        let running = self.running_among(&avds);
        avds.iter().map(|(name, dir)| self.describe_in(name, dir.as_deref(), &running)).collect()
    }

    /// Whether [`Android::listed_devices`] can see the AVDs: the error of an AVD folder that is
    /// there and can't be read. No folder is no AVDs, and one broken AVD is that row's matter.
    pub fn avds_readable(&self) -> Result<(), String> {
        readable_or_absent(&self.env.avd_home).map_err(|e| format!("can't read the AVD folder {}: {e}", self.env.avd_home.display()))
    }

    /// Whether [`Android::runtimes`] can see the SDK's system images, as [`Android::avds_readable`].
    pub fn images_readable(&self) -> Result<(), String> {
        let Some(root) = &self.env.sdk_root else { return Ok(()) };
        let images = root.join("system-images");
        readable_or_absent(&images).map_err(|e| format!("can't read the system images folder {}: {e}", images.display()))
    }

    /// AVD `name` as a booted device, from its config alone (no emulator lookup: the caller saw
    /// its process); `None` when no AVD has that name.
    pub fn running_info(&self, name: &str) -> Option<DeviceInfo> {
        if !self.env.has_avd(name) {
            return None;
        }
        let mut info = self.describe(name, &[]).info;
        info.state = DeviceState::Booted;
        Some(info)
    }

    /// The vCPUs AVD `name` asked for: the `-cores` its running emulator was started with, else its
    /// config's `hw.cpu.ncore`. `None` when no AVD has that name or its config can't be read.
    pub fn vcpus(&self, name: &str) -> Option<u32> {
        if !self.env.has_avd(name) {
            return None;
        }
        let line = self.running_of(name).and_then(|r| self.instance_command_line(&r));
        let started = line.and_then(|(argv, _)| sim_core::relaunch::flag_value(&argv, "cores")?.parse().ok());
        started.or_else(|| self.describe(name, &[]).avd.map(|a| a.cpus()))
    }

    /// Whether an AVD is named exactly `name` (its UDID), without loading or listing any: one
    /// stat of its pointer, in exact case ([`emu_avd::Env::has_avd`]).
    pub fn has_avd(&self, name: &str) -> bool {
        self.env.has_avd(name)
    }

    /// Resolves a UDID-or-name query (`booted` is the only running device) to a device. An exact
    /// AVD name loads just that AVD.
    pub fn device(&self, query: &str) -> Result<Device, String> {
        self.resolve(query, true)
    }

    /// [`Android::device`] among AVDs alone: a miss never asks adb for a physical phone. For a
    /// caller whose query is an AVD's name by construction (a capture id's tail).
    pub fn avd_device(&self, query: &str) -> Result<Device, String> {
        self.resolve(query, false)
    }

    /// The lookup behind both: `physical` asks adb's list only after no AVD matched at all, never
    /// for an AVD name, a serial a running emulator owns, or an ambiguous match.
    fn resolve(&self, query: &str, physical: bool) -> Result<Device, String> {
        // An adb serial names the AVD running on that console port, unless an AVD has that very
        // name ([`Android::avd_of_serial`]).
        let query = match self.avd_of_serial(query) {
            Some(avd) => avd?,
            None => query.to_owned(),
        };
        let query = query.as_str();
        // An exact AVD name (what every API call passes) is one stat of its pointer, and probes
        // that AVD alone: nothing lists the home.
        if self.env.has_avd(query) {
            return Ok(self.describe(query, &self.running_of(query).into_iter().collect::<Vec<_>>()));
        }
        let (devices, _) = self.candidates(query);
        let infos: Vec<DeviceInfo> = devices.iter().map(|d| d.info.clone()).collect();
        match select(&infos, query) {
            Selection::One(i) => devices.into_iter().nth(i).ok_or_else(|| format!("no device matches `{query}`")),
            Selection::None => {
                physical.then(|| self.physical_device(query)).flatten().ok_or_else(|| format!("no device matches `{query}`"))
            }
            Selection::Ambiguous => Err(sim_core::device::ambiguous(&infos, query, "a UDID")),
        }
    }

    /// The AVDs `query` could select among, and whether the home has any AVD at all. Every AVD,
    /// except that `booted` is decided by what is running alone: it loads only the running ones
    /// and one named like it, not every config.
    pub fn candidates(&self, query: &str) -> (Vec<Device>, bool) {
        let only_running = query.eq_ignore_ascii_case("booted");
        let advertised = if only_running { self.advertised() } else { Vec::new() };
        if advertised.iter().any(|r| r.simee) && self.env.list_avds().len() > BOOTED_ADVERTISED_MIN_AVDS {
            return self.booted_among_advertised(query, advertised);
        }
        self.candidates_listed(query, only_running, advertised)
    }

    /// [`Android::candidates`] over every AVD the home lists: each AVD's lock is read.
    fn candidates_listed(&self, query: &str, only_running: bool, advertised: Vec<Running>) -> (Vec<Device>, bool) {
        let avds = self.listed();
        let running = if only_running { self.running_among_advertised(&avds, advertised) } else { self.running_among(&avds) };
        let devices = avds
            .iter()
            .filter(|(name, _)| !only_running || name.eq_ignore_ascii_case(query) || running.iter().any(|r| r.avd_name == *name))
            .map(|(name, dir)| self.describe_in(name, dir.as_deref(), &running))
            .collect();
        (devices, !avds.is_empty())
    }

    /// [`Android::candidates`] for `booted` when a simee `emu` is advertising: the AVDs the
    /// advertisements name, the AVDs the host's qemu processes run (one pass over the process
    /// table, which finds a stock emulator that advertises nothing) and one named like the query
    /// are all that are looked at, so the call costs the same however many AVDs the home holds.
    fn booted_among_advertised(&self, query: &str, advertised: Vec<Running>) -> (Vec<Device>, bool) {
        let mut names: Vec<String> = advertised.iter().map(|r| r.avd_name.clone()).collect();
        names.extend(self.stock.qemu_avds());
        names.sort_unstable();
        names.dedup();
        let avds: Vec<(String, Option<PathBuf>)> = names
            .into_iter()
            .map(|n| {
                let dir = self.env.content_dir(&n).ok();
                (n, dir)
            })
            .filter(|(n, d)| d.is_some() || self.env.avd_home.join(format!("{n}.ini")).exists())
            .collect();
        let running = self.running_among_advertised(&avds, advertised);
        let mut devices: Vec<Device> = avds
            .iter()
            .filter(|(name, _)| running.iter().any(|r| r.avd_name == *name))
            .map(|(name, dir)| self.describe_in(name, dir.as_deref(), &running))
            .collect();
        // An AVD named like the query ("booted") is a candidate too, as on the full path.
        if !devices.iter().any(|d| d.info.udid == query) && self.env.avd_home.join(format!("{query}.ini")).exists() {
            devices.push(self.describe(query, &running));
        }
        (devices, true)
    }

    fn describe(&self, name: &str, running: &[Running]) -> Device {
        self.describe_in(name, self.env.content_dir(name).ok().as_deref(), running)
    }

    /// [`Android::describe`] for an AVD whose directory is resolved already.
    fn describe_in(&self, name: &str, dir: Option<&Path>, running: &[Running]) -> Device {
        let running = running.iter().find(|r| r.avd_name == name).cloned();
        let state = if running.is_some() { DeviceState::Booted } else { DeviceState::Shutdown };
        let mut info = DeviceInfo {
            udid: name.to_owned(),
            name: name.to_owned(),
            state,
            runtime_id: String::new(),
            device_type_id: "custom".into(),
            available: false,
            platform: Platform::Android,
            form_factor: None,
            sub_platform: None,
            runner: running.as_ref().map(|r| if r.simee { Runner::Simee } else { Runner::Stock }),
            physical: false,
        };
        let loaded = dir.map(|dir| self.env.load_in(name, dir.to_path_buf()));
        let (avd, load_error) = match loaded {
            Some(Ok(a)) => (Some(a), None),
            Some(Err(e)) => (None, Some(e.to_string())),
            None => (None, None),
        };
        if let Some(avd) = &avd {
            let profile = avd.profile();
            info = info.with_kind(Some(profile.kind));
            info.name = avd.get("avd.ini.displayname").unwrap_or(name).to_owned();
            info.runtime_id = runtime_id(&avd.sysdir);
            info.device_type_id = avd.get("hw.device.name").unwrap_or("custom").to_owned();
            info.available = true;
        }
        Device { info, avd, load_error, running }
    }

    /// The AVD home this backend searches (`ANDROID_AVD_HOME`, else `~/.android/avd`).
    pub fn avd_home(&self) -> &Path {
        &self.env.avd_home
    }

    /// Installed system images, as runtimes (`system-images;android-36;google_apis;arm64-v8a`).
    pub fn runtimes(&self) -> Vec<RuntimeInfo> {
        let Some(root) = &self.env.sdk_root else { return Vec::new() };
        let mut out = Vec::new();
        let dirs =
            |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect::<Vec<_>>();
        for platform in dirs(&root.join("system-images")) {
            for tag in dirs(&platform) {
                for abi in dirs(&tag) {
                    if !abi.join("system.img").is_file() && !abi.join("kernel-ranchu").is_file() {
                        continue;
                    }
                    let props = std::fs::read_to_string(abi.join("source.properties")).map(|t| emu_avd::parse_ini(&t)).unwrap_or_default();
                    let api = props.get("AndroidVersion.ApiLevel").cloned().unwrap_or_default();
                    let tag_name = tag.file_name().map(|t| t.to_string_lossy().into_owned()).unwrap_or_default();
                    out.push(RuntimeInfo {
                        identifier: runtime_id(&abi),
                        name: format!("Android {api} ({tag_name})"),
                        version: api,
                        build: props.get("Pkg.Revision").cloned().unwrap_or_default(),
                        available: true,
                        platform: Platform::Android,
                        availability_error: None,
                        availability_fix: None,
                        supported_device_types: Vec::new(),
                    });
                }
            }
        }
        out.sort_by(|a, b| a.identifier.cmp(&b.identifier));
        out
    }

    /// Why an AVD made from `system_image` (`system-images;android-36;google_apis;x86_64`) couldn't
    /// boot on this host ([`Device::boot_blocker`]'s reasons), `None` when it could or the name
    /// isn't an image's.
    pub fn create_blocker(system_image: &str) -> Option<String> {
        create_blocker(std::env::consts::OS, std::env::consts::ARCH, system_image)
    }

    /// Creates an AVD from an installed system image, shaped like `form_factor` (else like the
    /// image's own kind: a phone for mobile images, a watch for Wear OS, ...). Rejects a form
    /// factor the image can't boot, such as a tablet from a Wear OS image.
    pub fn create(&self, name: &str, system_image: &str, form_factor: Option<FormFactor>) -> Result<DeviceInfo, String> {
        self.create_device(name, system_image, form_factor, None, None)
    }

    /// [`Android::create`] following a hardware definition, as avdmanager's `-d` does: a
    /// foldable's (`pixel_fold`, `surface_duo`; [`sim_core::fold::devices`]) screen and hinge.
    /// `created_by` tags the AVD with who made it (`config.ini`'s
    /// [`sim_core::storage::CREATED_BY_KEY`], what `reclaim {created_by}` selects; #1495).
    pub fn create_device(
        &self,
        name: &str,
        system_image: &str,
        form_factor: Option<FormFactor>,
        device: Option<&str>,
        created_by: Option<&str>,
    ) -> Result<DeviceInfo, String> {
        self.create_device_with(name, system_image, form_factor, device, created_by, &sim_core::android_hw::CreateHw::default())
    }

    /// [`Android::create_device`] with `hw`'s screen, RAM, heap, cores and data partition in place
    /// of the form factor's (#2515): what `avdmanager` takes as `-d` hardware overrides.
    pub fn create_device_with(
        &self,
        name: &str,
        system_image: &str,
        form_factor: Option<FormFactor>,
        device: Option<&str>,
        created_by: Option<&str>,
        hw: &sim_core::android_hw::CreateHw,
    ) -> Result<DeviceInfo, String> {
        if let Some(tag) = created_by.filter(|t| !sim_core::storage::valid_tag(t)) {
            return Err(format!("`created_by` '{tag}' isn't a tag (lowercase letters, digits, - and _, at most 32)"));
        }
        let hardware = match device {
            None => None,
            Some(d) => Some(sim_core::fold::device(d).ok_or_else(|| {
                let known: Vec<&str> = sim_core::fold::devices().iter().map(|d| d.id).collect();
                format!("unknown device `{d}` (foldables: {})", known.join(", "))
            })?),
        };
        let form_factor = match (form_factor, &hardware) {
            (Some(f), Some(h)) if f != FormFactor::Foldable => return Err(format!("{} is a foldable, not {}", h.name, f.as_str())),
            (None, Some(_)) => Some(FormFactor::Foldable),
            (f, _) => f,
        };
        let sysdir = sysdir_path(system_image)?;
        let installed: Vec<String> = self.runtimes().into_iter().map(|r| r.identifier).collect();
        sim_core::android_image::check_installed(&sysdir, &installed)?;
        let tag = sysdir.split('/').nth(2).unwrap_or_default().to_owned();
        let image = android_profile(|k| (k == "tag.id").then(|| tag.clone())).kind.form_factor;
        let wanted = form_factor.unwrap_or(image);
        let kind = Kind::new(Platform::Android, wanted).map_err(|e| e.to_string())?;
        let mobile = |f: FormFactor| matches!(f, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable);
        if wanted != image && !(mobile(wanted) && mobile(image)) {
            let label = Kind::new(Platform::Android, image).map(|k| k.label()).unwrap_or_default();
            return Err(format!("system image `{system_image}` (tag `{tag}`) boots {label} devices, not {}", wanted.as_str()));
        }
        let mut profile = kind.image_profile(&tag);
        if let Some(h) = &hardware {
            profile = profile.with_screen(h.lcd.0, h.lcd.1, sim_core::form_factor::Density::Dpi(h.lcd.2));
            if let Some(fold) = &mut profile.fold {
                fold.angle = h.hinge.default;
                if let Some(r) = h.hinge.folded {
                    (fold.folded_width, fold.folded_height) = (r.width, r.height);
                }
            }
        }
        let mut new = NewAvd::for_profile(name, &sysdir, &profile);
        if let Some(tag) = created_by {
            new.extra.push((sim_core::storage::CREATED_BY_KEY.to_owned(), tag.to_owned()));
        }
        if let Some((w, h, dpi)) = hw.lcd {
            let dpi = dpi.unwrap_or(new.lcd.2);
            new = new.with_lcd((w, h, dpi));
        }
        new.ram_mb = hw.ram_mb.unwrap_or(new.ram_mb);
        new.cores = hw.cores.unwrap_or(new.cores);
        for (key, value) in hw.extra() {
            new.extra.retain(|(k, _)| *k != key);
            new.extra.push((key, value));
        }
        self.env.create_avd(&new).map_err(|e| e.to_string())?;
        Ok(self.describe(name, &[]).info)
    }

    /// Creates AVD `name` from `golden`, a stopped AVD that has booted under simee, with
    /// copy-on-write clones of its settled disks (`emu_avd::Env::clone_avd`): it boots warm,
    /// without first boot, and takes no disk space until it writes.
    pub fn clone_avd(&self, golden: &str, name: &str) -> Result<DeviceInfo, String> {
        self.env.clone_avd(golden, name).map_err(|e| e.to_string())?;
        Ok(self.describe(name, &[]).info)
    }

    /// Tags AVD `name`, just made by `clone` or `import`, with who made it: `config.ini`'s
    /// [`sim_core::storage::CREATED_BY_KEY`], as [`Android::create_device`] writes it (#1495).
    pub fn tag_created(&self, name: &str, tag: &str) -> Result<(), String> {
        if !sim_core::storage::valid_tag(tag) {
            return Err(format!("`created_by` '{tag}' isn't a tag (lowercase letters, digits, - and _, at most 32)"));
        }
        self.env.set_config(name, sim_core::storage::CREATED_BY_KEY, tag).map(drop).map_err(|e| e.to_string())
    }

    /// Renames `device`: its display name becomes `name` (trimmed and checked by
    /// [`sim_core::device::checked_name`] against every other AVD's id and display name, under a lock on the AVD home). The AVD's id,
    /// folder and `.ini` stay. Works on a running AVD too. Returns the device as it now lists and
    /// the display name it had.
    pub fn rename_avd(&self, device: &Device, name: &str) -> Result<(DeviceInfo, String), String> {
        // The listing, the check and the write run under the AVD home's lock, so two renames to one
        // name (from two connections or two processes) can't both pass the check.
        let _lock = StateLock::take(&self.env.avd_home, "simee-rename")?;
        let all = self.devices();
        let name = sim_core::device::checked_name(name, &device.info.udid, all.iter().map(|d| (d.udid.as_str(), d.name.as_str())), [])?;
        self.env.set_display_name(&device.info.udid, &name).map_err(|e| e.to_string())?;
        Ok((self.describe(&device.info.udid, &[]).info, device.info.name.clone()))
    }

    /// Exports `device`, which must be shut down, to a bundle at `to` (`emu_avd::Env::export_avd`):
    /// a `.tar` file, else a new directory.
    pub fn export_avd(&self, device: &Device, to: &Path, opts: &emu_avd::bundle::Options) -> Result<emu_avd::bundle::Exported, String> {
        if device.running.is_some() {
            return Err(format!("{} must be shut down to export it", device.info.name));
        }
        self.env.export_avd(&device.info.udid, to, opts).map_err(|e| e.to_string())
    }

    /// Imports the bundle at `from` as a new AVD `name` (`emu_avd::Env::import_avd`; with
    /// `allow_mismatch`, onto another revision of the same system image).
    pub fn import_avd(&self, from: &Path, name: &str, allow_mismatch: bool) -> Result<(DeviceInfo, emu_avd::bundle::Imported), String> {
        let imported = self.env.import_avd(from, name, allow_mismatch).map_err(|e| e.to_string())?;
        Ok((self.describe(name, &[]).info, imported))
    }

    /// Boots every AVD in `avds` (those not running yet), at most `concurrency` at a time, each
    /// on its own console port handed out here from `first_port` up ([`allocate_ports`]), and
    /// waits for each like [`Device::boot`]. One result per AVD, in order: how long it took from
    /// launch to booted, or why it didn't. A device that fails doesn't stop the others; the next
    /// one starts as soon as any finishes.
    pub fn boot_many(&self, avds: &[String], concurrency: usize, timeout: Duration, first_port: u16) -> Result<Vec<BootOutcome>, String> {
        self.boot_many_hooked(avds, concurrency, timeout, first_port, &[], &Unhooked)
    }

    /// [`Android::boot_many`] with `flags` added to each emu launch ([`BALLOON_FLAG`]) and `hook`
    /// asked before each AVD starts and told as each finishes (see [`BootHook`]); the window,
    /// ports and timeouts are the same. An AVD the hook stopped is in the result with the hook's
    /// reason as its error.
    pub fn boot_many_hooked(
        &self,
        avds: &[String],
        concurrency: usize,
        timeout: Duration,
        first_port: u16,
        flags: &[&str],
        hook: &dyn BootHook,
    ) -> Result<Vec<BootOutcome>, String> {
        let locks = emu_avd::port_lock_dir();
        let free = |p: u16| port_usable(locks.as_deref(), p, port_free);
        self.boot_window(avds, concurrency, timeout, first_port, free, |d, port| d.farm_launch_command(port, flags), hook)
    }

    #[cfg(all(test, unix))]
    fn boot_many_with(
        &self,
        avds: &[String],
        concurrency: usize,
        timeout: Duration,
        first_port: u16,
        free: impl Fn(u16) -> bool + Sync,
        launch: impl Fn(&Device, u16) -> Command + Sync,
    ) -> Result<Vec<BootOutcome>, String> {
        self.boot_window(avds, concurrency, timeout, first_port, free, launch, &Unhooked)
    }

    #[allow(clippy::too_many_arguments)]
    fn boot_window(
        &self,
        avds: &[String],
        concurrency: usize,
        timeout: Duration,
        first_port: u16,
        free: impl Fn(u16) -> bool + Sync,
        launch: impl Fn(&Device, u16) -> Command + Sync,
        hook: &dyn BootHook,
    ) -> Result<Vec<BootOutcome>, String> {
        let running = self.running();
        let devices: Vec<Device> = avds.iter().map(|a| self.device(a)).collect::<Result<_, _>>()?;
        let taken: Vec<u16> = running.iter().flat_map(|r| [r.console_port, r.adb_port]).collect();
        let to_start = devices.iter().filter(|d| d.running.is_none()).count();
        let last = *emu_ports()?.end();
        let handed = allocate_ports(to_start, first_port, last, &taken, &free)?;
        // Where a device whose pair was taken after all (another farm, or a bare emu started by
        // another tool, claimed it between our probe and emu's claim) looks for its next one.
        let spare = std::sync::Mutex::new(handed.iter().max().map_or(first_port, |p| p + 2));
        let retry_port = |taken_now: &[u16]| -> Option<u16> {
            let mut from = spare.lock().unwrap_or_else(|e| e.into_inner());
            let p = allocate_ports(1, *from, last, taken_now, &free).ok()?.first().copied()?;
            *from = p + 2;
            Some(p)
        };
        let mut ports = handed.into_iter();
        let jobs: Vec<(Device, u16)> = devices
            .into_iter()
            .map(|d| {
                let port = match &d.running {
                    Some(r) => r.console_port,
                    None => ports.next().unwrap_or_default(),
                };
                (d, port)
            })
            .collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: std::sync::Mutex<Vec<Option<BootOutcome>>> = std::sync::Mutex::new(vec![None; jobs.len()]);
        std::thread::scope(|s| {
            for _ in 0..concurrency.clamp(1, jobs.len().max(1)) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((d, port)) = jobs.get(i) else { break };
                        if let Err(why) = hook.start(i) {
                            let outcome = BootOutcome { avd: d.info.udid.clone(), console_port: *port, result: Err(why), note: None };
                            results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(outcome);
                            continue;
                        }
                        // Live, not the snapshot above: another caller may have started it since,
                        // and then the window waits on that emulator instead of launching one.
                        let now = d.live(self);
                        let d = now.as_ref().unwrap_or(d);
                        let port = d.running.as_ref().map_or(port, |r| &r.console_port);
                        let (mut port, mut tries) = (*port, 0);
                        let started = Instant::now();
                        let result = loop {
                            let r = d
                                .boot_launching(self, timeout, || launch(d, port), &|| hook.launching(i), &|| hook.undo(i))
                                .map(|note| (started.elapsed(), note));
                            match r {
                                Err(e) if e.contains(emu_avd::PORT_TAKEN) && tries < PORT_RETRIES => {
                                    tries += 1;
                                    let taken_now: Vec<u16> = self.running().iter().flat_map(|r| [r.console_port, r.adb_port]).collect();
                                    match retry_port(&taken_now) {
                                        Some(p) => port = p,
                                        None => break Err(e),
                                    }
                                }
                                r => break r,
                            }
                        };
                        let (result, note) = match result {
                            Ok((took, note)) => (Ok(took), note),
                            Err(e) => (Err(e), None),
                        };
                        let outcome = BootOutcome { avd: d.info.udid.clone(), console_port: port, result, note };
                        hook.finished(i, &outcome);
                        results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(outcome);
                    }
                });
            }
        });
        Ok(results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().flatten().collect())
    }

    /// Deletes a stopped AVD (its directory and pointer file). A head unit still running for it
    /// (`car_start`) is stopped first: its record goes with the directory, and nothing could find
    /// it afterwards.
    pub fn delete(&self, device: &Device) -> Result<(), String> {
        if device.running.is_some() {
            return Err(format!("{} is running; shut it down first", device.info.name));
        }
        device.stop_head_unit(self).map_err(|e| format!("{}'s head unit: {e}; not deleting it", device.info.name))?;
        // Also refuses one a stock emulator holds that hasn't advertised itself (its lock files).
        self.env
            .delete_avd_with(&device.info.udid, self.running_dir.as_deref(), &|pid| self.stock.host_args(pid))
            .map_err(|e| e.to_string())
    }

    /// What moving AVD `name` to the AVD home `home` would do (`emu_avd::Env::plan_relocate`).
    pub fn plan_relocate(&self, name: &str, home: &Path) -> Result<emu_avd::relocate::Plan, String> {
        self.env.plan_relocate(name, home).map_err(|e| e.to_string())
    }

    /// Moves the stopped AVD `name` to the AVD home `home` (`emu_avd::Env::relocate`), its head
    /// unit stopped first as [`Android::delete`] does. `name` may be one an interrupted move has
    /// already taken out of this home.
    pub fn relocate(&self, name: &str, home: &Path) -> Result<emu_avd::relocate::Moved, String> {
        if let Ok(d) = self.device(name) {
            if d.running.is_some() {
                return Err(format!("{} is running; shut it down first", d.info.name));
            }
            d.stop_head_unit(self).map_err(|e| format!("{}'s head unit: {e}; not moving it", d.info.name))?;
        }
        self.env.relocate(name, home, self.running_dir.as_deref(), &|pid| self.stock.host_args(pid)).map_err(|e| e.to_string())
    }

    /// Shuts `device` down ([`Device::shutdown`]), stopping its head unit (`car_start`) and that
    /// forward first, best effort: one that can't be stopped doesn't keep the device up.
    pub fn shutdown(&self, device: &Device) -> Result<(), String> {
        let _ = device.stop_head_unit(self);
        device.shutdown()
    }

    /// Has the running guest write what it holds in memory to its disks (`sync`), for a stop that
    /// follows: the emulator ends the machine as a power cut does, so what the guest hasn't written is
    /// lost. Never takes longer than `limit`, also when adb or the guest doesn't answer: the error then
    /// says so, and the stop goes on without it.
    pub fn sync_guest(&self, device: &Device, limit: Duration) -> Result<(), String> {
        let (android, on) = (self.clone(), device.clone());
        // On its own thread: finding adb and starting its server have no limit of their own.
        sim_core::device_stuck::bounded(limit, move || on.adb(&android)?.shell("sync", limit).map(drop))
            .unwrap_or_else(|| Err(format!("{} didn't finish writing to its disks within {limit:?}", device.info.name)))
    }

    /// `adb`, from the SDK's platform-tools or the PATH.
    pub fn adb(&self) -> Option<PathBuf> {
        self.env
            .sdk_adb()
            .or_else(|| Command::new("adb").arg("version").output().ok().filter(|o| o.status.success()).map(|_| PathBuf::from("adb")))
    }
}

/// What [`Android::boot_many_hooked`]'s window tells and asks its caller about each AVD, from the
/// window's threads; `i` is the AVD's place in `avds`.
pub trait BootHook: Sync {
    /// Asked before AVD `i` starts: `Err(why)` starts no more (each AVD not started fails with
    /// `why`).
    fn start(&self, i: usize) -> Result<(), String>;
    /// Asked just before the window launches an emulator for AVD `i`, which no emulator runs at
    /// that instant: `Err(why)` launches none (`why` is its error). Never asked for an AVD that
    /// was running (or starting under another caller) when its turn came: the window only waits
    /// on that one, so only an AVD this says yes to is the caller's own.
    fn launching(&self, i: usize) -> Result<(), String>;
    /// Asked while AVD `i` boots: once the call is canceled, what becomes of the emulator the window
    /// launched for it. The wait ends then.
    fn undo(&self, _i: usize) -> Option<Undo> {
        None
    }
    /// AVD `i` finished, booted or not.
    fn finished(&self, i: usize, outcome: &BootOutcome);
}

/// The hook of a plain [`Android::boot_many`]: every AVD starts, nothing is told.
struct Unhooked;

impl BootHook for Unhooked {
    fn start(&self, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn launching(&self, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn finished(&self, _: usize, _: &BootOutcome) {}
}

/// One device's result in [`Android::boot_many`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootOutcome {
    pub avd: String,
    /// Its console port (`emulator-<port>`); adb is the next one.
    pub console_port: u16,
    /// Launch to booted, or why it didn't boot.
    pub result: Result<Duration, String>,
    /// What a boot that succeeded waited out on the way, such as an "isn't responding" dialog
    /// ([`Device::boot_asking`]).
    pub note: Option<String>,
}

pub use emu_avd::{parse_ports, set_ports_override};

/// The console ports simee's boots pick from, adb on each + 1: `$SIMEE_EMU_PORTS` (or the desktop's
/// setting) when set, else stock's range, 5554 to 5682. An unusable variable is an error.
pub fn emu_ports() -> Result<std::ops::RangeInclusive<u16>, String> {
    emu_avd::emu_ports()
}

/// How many other pairs [`Android::boot_many`] tries for a device whose emu reports its pair
/// taken ([`emu_avd::PORT_TAKEN`]).
const PORT_RETRIES: usize = 3;

/// Whether console or adb port `p` is usable: no simee instance holds its claim in `locks`
/// (`<locks>/<p>.lock`, taken by emu before it probes or binds, so one that's starting counts)
/// and `bind` says it's free now.
pub fn port_usable(locks: Option<&Path>, p: u16, bind: impl Fn(u16) -> bool) -> bool {
    !locks.is_some_and(|d| emu_avd::port_claimed(d, p)) && bind(p)
}

/// Console ports for `n` devices launched together: even ports from `first` to `last` whose
/// console and adb ports aren't `taken` (advertised by a running emulator, stock or simee) and
/// are `free` (in [`Android::boot_many`]: not claimed by a starting simee, [`port_usable`],
/// and free to bind now). One allocator hands out every pair, so devices launched at once never
/// probe their way to the same one. Another allocator (a second farm, a bare `emu`) can still
/// claim a pair between this probe and emu's own claim; emu then exits with
/// [`emu_avd::PORT_TAKEN`] and `boot_many` moves that device to another pair.
pub fn allocate_ports(n: usize, first: u16, last: u16, taken: &[u16], free: &dyn Fn(u16) -> bool) -> Result<Vec<u16>, String> {
    let start = first + first % 2;
    let ports: Vec<u16> =
        (start..=last).step_by(2).filter(|&p| !taken.contains(&p) && !taken.contains(&(p + 1)) && free(p) && free(p + 1)).take(n).collect();
    if ports.len() < n {
        return Err(format!("only {} free console/adb port pairs in {first}..{last} for {n} devices", ports.len()));
    }
    Ok(ports)
}

fn port_free(p: u16) -> bool {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, p)).is_ok()
}

/// `system-images;android-36;google_apis;arm64-v8a` for an image directory.
fn runtime_id(sysdir: &Path) -> String {
    let parts: Vec<String> = sysdir.components().rev().take(4).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    match parts.as_slice() {
        [abi, tag, platform, root] if root == "system-images" => format!("system-images;{platform};{tag};{abi}"),
        _ => sysdir.display().to_string(),
    }
}

/// `system-images/android-36/google_apis/arm64-v8a` from either the SDK package form
/// (`system-images;android-36;google_apis;arm64-v8a`) or the path form.
fn sysdir_path(image: &str) -> Result<String, String> {
    let path = image.replace(';', "/");
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["system-images", platform, tag, abi] => Ok(format!("system-images/{platform}/{tag}/{abi}")),
        [platform, tag, abi] => Ok(format!("system-images/{platform}/{tag}/{abi}")),
        _ => Err(format!("system image `{image}` should look like system-images;android-36;google_apis;arm64-v8a")),
    }
}

/// [`Android::create_blocker`] on host `os`/`arch`.
fn create_blocker(os: &str, arch: &str, system_image: &str) -> Option<String> {
    let sysdir = sysdir_path(system_image).ok()?;
    let [_, platform, tag, abi] = sysdir.split('/').collect::<Vec<_>>()[..] else { return None };
    let named = platform.strip_prefix("android-");
    boot_blocker_with_fix(os, arch, abi == "x86_64", named.and_then(emu_avd::major_api), named.map(|api| (api, tag)), false)
}

/// The `emu` binary: `$SIMEE_EMU` (or `$EMU_BIN`) if set, else the release build: an `emu` beside
/// this executable, or beside the file it links to, unless that is a debug build's, else the one this app's package installed
/// (`packaged_emu`), else this checkout's `target/release/emu`;
/// a debug `emu` only when there is no release one (a debug guest boots several times slower, so
/// a debug simee or desktop must not pick it up just because it sits beside them), else the PATH.
/// A release `emu` in this checkout older than the sources is used, with a note on stderr that
/// it is stale: simee never builds it behind your back (`cargo build --release -p simee-emu`).
pub fn emu_binary() -> PathBuf {
    let var = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let chosen = choose_emu(var("SIMEE_EMU").or_else(|| var("EMU_BIN")), exe.as_deref(), &target, Path::is_file);
    if is_checkout_release(&chosen, &target) {
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| {
            if let Some(note) = stale_note(&chosen, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")) {
                sim_core::serve_log::warn("sim_android", &note);
            }
        });
    }
    chosen
}

/// Whether the `emu` [`emu_binary`] chose exists, so a boot refuses before launching anything:
/// the error lists every place looked and the install route for this package (#2368).
pub fn check_emu() -> Result<(), String> {
    let bin = emu_binary();
    let path = std::env::var("PATH").ok();
    let found = if bin.components().count() > 1 {
        bin.is_file()
    } else {
        path.as_deref().is_some_and(|p| resolve_bare_emu(&bin, sim_core::exe::Os::HOST, p, Path::is_file).is_some())
    };
    if found {
        return Ok(());
    }
    let var = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let explicit = var("SIMEE_EMU").or_else(|| var("EMU_BIN"));
    let exe = std::env::current_exe().ok();
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let os = sim_core::exe::Os::HOST;
    let places = sim_core::emu_help::places(os, explicit.as_deref(), &emu_candidates(os, exe.as_deref(), &target), path.as_deref());
    let canon = exe.as_deref().map(|e| std::fs::canonicalize(e).unwrap_or_else(|_| e.to_path_buf()));
    Err(sim_core::emu_help::not_found(&places, sim_core::emu_help::Package::of(canon.as_deref())))
}

/// Whether `emu` is a release binary under `target`, compared canonically: the running
/// executable's path is resolved, `target` (built from `CARGO_MANIFEST_DIR/../../target`) isn't.
fn is_checkout_release(emu: &Path, target: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (emu, target) = (canon(emu), canon(target));
    emu.starts_with(&target) && emu.parent().is_some_and(|d| d.ends_with("release"))
}

/// Which `emu` to start (see [`emu_binary`]): `explicit` wins as given; else the first of
/// [`emu_candidates`], then `emu` on the PATH. `is_file` says which of those exist.
pub fn choose_emu(explicit: Option<PathBuf>, exe: Option<&Path>, target: &Path, is_file: impl Fn(&Path) -> bool) -> PathBuf {
    choose_emu_for(sim_core::exe::Os::HOST, explicit, exe, target, is_file)
}

/// The `emu` a package installs for its desktop app: `<prefix>/libexec/<name>` when `exe` runs from
/// `<prefix>/<name>.app/Contents/MacOS/`, as Homebrew's does (#5953). The app holds no `emu`, and
/// the one on the `PATH` is a script there, or missing when the app is opened from Finder.
fn packaged_emu(exe: &Path, name: &str) -> Option<PathBuf> {
    let app = exe.parent().filter(|d| d.ends_with("Contents/MacOS"))?.parent()?.parent()?;
    app.extension().filter(|e| *e == "app")?;
    Some(app.with_file_name("libexec").join(name))
}

/// The files [`choose_emu_for`] considers, in its order, labeled: beside `exe` as it was invoked, then
/// beside the file it links to ([`sim_core::exe::invoked_and_linked`], #6027), each unless that is a
/// debug build's and each followed by `packaged_emu`'s; `target/release`; beside a debug `exe`;
/// `target/debug` (then the PATH). The "looked in" list of [`check_emu`] comes from here.
pub fn emu_candidates(os: sim_core::exe::Os, exe: Option<&Path>, target: &Path) -> Vec<(String, PathBuf)> {
    let name = sim_core::exe::file_name("emu", os);
    let (mut out, mut debug) = (Vec::new(), Vec::new());
    let exes = exe.map(sim_core::exe::invoked_and_linked).unwrap_or_default();
    for (exe, what) in exes.iter().zip(["beside this executable", "beside the file this executable links to"]) {
        let is_debug = exe.parent().is_some_and(|d| d.ends_with("debug") || d.ends_with("deps"));
        if is_debug { &mut debug } else { &mut out }.push((what.to_owned(), exe.with_file_name(&name)));
        out.extend(packaged_emu(exe, &name).map(|p| ("this app's package".to_owned(), p)));
    }
    out.push(("a checkout's release build".to_owned(), target.join("release").join(&name)));
    out.extend(debug);
    out.push(("a checkout's debug build".to_owned(), target.join("debug").join(&name)));
    out
}

/// [`choose_emu`] for the program naming of `os`: `emu.exe` on Windows, `emu` elsewhere (#1368).
/// The bare PATH fallback stays `emu`: the host's process spawn and [`sim_core::exe::find`] add
/// the extension.
pub fn choose_emu_for(
    os: sim_core::exe::Os,
    explicit: Option<PathBuf>,
    exe: Option<&Path>,
    target: &Path,
    is_file: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    emu_candidates(os, exe, target).into_iter().map(|(_, p)| p).find(|p| is_file(p)).unwrap_or_else(|| PathBuf::from("emu"))
}

/// The file `bin` is when it is a bare name: what `Command::new` runs on `os`, which on Windows
/// is only `<name>.exe` (no PATHEXT, so an `emu.cmd` on the PATH is not `emu`). `None` when `bin`
/// has a directory (it is that file or nothing). `path` is the `PATH` value, `is_file` the probe.
pub fn resolve_bare_emu(bin: &Path, os: sim_core::exe::Os, path: &str, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let name = sim_core::exe::file_name(bin.to_str()?, os);
    sim_core::exe::split_path(path, os).into_iter().map(|d| d.join(&name)).find(|p| is_file(p))
}

/// What starting `bin` will run on `os`: its staged `<dir>/emulator/<emu>` (see [`emulator_path`];
/// a Windows release ships `emulator\emu.exe` beside `emu.exe`) when `is_current(staged, bin)`
/// says it is what staging would leave, else `bin` itself (a stale or missing one is restaged by
/// the launch, from `bin`). A bare name has no staged path and runs as is.
pub fn launch_target(bin: &Path, os: sim_core::exe::Os, is_current: impl Fn(&Path, &Path) -> bool) -> PathBuf {
    let staged = emulator_path(bin).map(|p| match p.file_name().and_then(|n| n.to_str()) {
        Some(n) => p.with_file_name(sim_core::exe::file_name(n, os)),
        None => p,
    });
    staged.filter(|p| is_current(p, bin)).unwrap_or_else(|| bin.to_path_buf())
}

/// The `emu` doctor reports: [`emu_binary`] found the way the launch finds it (a bare name on the
/// PATH as `Command` does), then [`launch_target`] for a path with a directory, then the program behind
/// it when that is a script (`behind_script`). `None` when it isn't a file.
pub fn emu_launch_preview() -> Option<PathBuf> {
    preview_launch(emu_binary()).map(behind_script)
}

/// The program a script at `emu` starts, else `emu`: Homebrew's `bin/emu` is a script, and a script
/// has no signature for doctor to read (#5953).
fn behind_script(emu: PathBuf) -> PathBuf {
    use std::io::Read;
    let mut head = Vec::new();
    // A real emu is tens of megabytes: read only what a short script can hold.
    let read = std::fs::File::open(&emu).and_then(|f| f.take(4096).read_to_end(&mut head));
    let target = read.ok().and_then(|_| sim_core::emu_help::exec_target(std::str::from_utf8(&head).ok()?));
    target.filter(|p| p.is_file()).unwrap_or(emu)
}

fn preview_launch(bin: PathBuf) -> Option<PathBuf> {
    use sim_core::exe::Os;
    if bin.components().count() > 1 {
        // The launch stages beside the real file (a symlinked emu is resolved first on unix).
        #[cfg(unix)]
        let bin = std::fs::canonicalize(&bin).unwrap_or(bin);
        return bin.is_file().then(|| launch_target(&bin, Os::HOST, staged_is_current));
    }
    // A bare name is run by `Command` as found on the PATH, never staged.
    resolve_bare_emu(&bin, Os::HOST, &std::env::var("PATH").ok()?, Path::is_file)
}

/// Where `emu` runs from so its path contains `emulator`, or `None` when `bin` already does (an SDK
/// overlay's `emulator/emulator`) or has no directory (a bare name, found on the PATH). A stock
/// emulator run with `-grpc` empties `avd/running/` when it starts and exits and keeps only the
/// advertisements of processes whose executable path contains `emulator` (#984): `<dir>/emu`
/// runs as `<dir>/emulator/emu`, a hard link (a symlink resolves to the target's path), so stock
/// keeps simee's `pid_<pid>.ini`. The process is still named `emu`.
pub fn emulator_path(bin: &Path) -> Option<PathBuf> {
    if bin.as_os_str().to_string_lossy().contains("emulator") {
        return None;
    }
    let dir = bin.parent().filter(|d| !d.as_os_str().is_empty())?;
    Some(dir.join("emulator").join(bin.file_name()?))
}

/// The path to start `bin` by: its [`emulator_path`], hard-linked to `bin` first unless it
/// already is, else `bin` itself with the reason it couldn't be (an unwritable directory, another
/// filesystem): the running-instance keeper (#989) then restores what stock removes.
#[cfg(unix)]
pub fn stage_emulator_path(bin: &Path) -> Result<PathBuf, String> {
    // A symlinked `emu` is resolved first: a hard link to the symlink itself would be another
    // symlink, dangling when it is relative.
    let real = std::fs::canonicalize(bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let bin = real.as_path();
    let Some(link) = emulator_path(bin) else { return Ok(bin.to_path_buf()) };
    if staged_is_current(&link, bin) {
        return Ok(link);
    }
    let dir = link.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Linked beside, then renamed over: a running emu keeps its file, a concurrent launch sees
    // the old link or the new one, never none.
    let tmp = unique_tmp(dir);
    let _ = std::fs::remove_file(&tmp);
    std::fs::hard_link(bin, &tmp).map_err(|e| format!("linking {} to {}: {e}", bin.display(), tmp.display()))?;
    std::fs::rename(&tmp, &link).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", link.display())
    })?;
    Ok(link)
}

/// A staging temp file in `dir`, unique per call: `boot_many` stages from several threads of one
/// process at once.
fn unique_tmp(dir: &Path) -> PathBuf {
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(".emu.{}.{call}", std::process::id()))
}

/// Whether the staged `link` is what staging would leave for `src`: the same inode where staging
/// hard-links (unix), else the same length and not older (a copy).
fn staged_is_current(link: &Path, src: &Path) -> bool {
    let (Ok(have), Ok(want)) = (std::fs::metadata(link), std::fs::metadata(src)) else { return false };
    #[cfg(unix)]
    {
        use sim_core::hostfs::MetadataExt;
        (have.dev(), have.ino()) == (want.dev(), want.ino())
    }
    #[cfg(not(unix))]
    {
        copy_is_current(&have, &want)
    }
}

#[cfg_attr(unix, allow(dead_code))]
fn copy_is_current(have: &std::fs::Metadata, want: &std::fs::Metadata) -> bool {
    have.len() == want.len() && have.modified().ok() >= want.modified().ok()
}

/// [`stage_emulator_path`] for hosts without hard-link inodes to compare (Windows): the shipped
/// `emulator\emu.exe` when it is as long and at least as new as `bin`, else a copy of `bin` there
/// (beside, then renamed over). A copy in use by a running emu can't be replaced; that is the
/// error, and the caller starts `bin` as is.
#[cfg_attr(unix, allow(dead_code))]
pub fn stage_emulator_copy(bin: &Path) -> Result<PathBuf, String> {
    let name = bin.file_name().and_then(|n| n.to_str()).map(|n| sim_core::exe::file_name(n, sim_core::exe::Os::Windows));
    let bin = &match (emulator_path(bin), name) {
        (Some(p), Some(n)) => (bin.to_path_buf(), p.with_file_name(n)),
        _ => return Ok(bin.to_path_buf()),
    };
    let (bin, link) = (&bin.0, &bin.1);
    let src = std::fs::metadata(bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    if std::fs::metadata(link).is_ok_and(|have| copy_is_current(&have, &src)) {
        return Ok(link.clone());
    }
    let dir = link.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = unique_tmp(dir);
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(bin, &tmp).map_err(|e| format!("copying {} to {}: {e}", bin.display(), tmp.display()))?;
    std::fs::rename(&tmp, link).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", link.display())
    })?;
    Ok(link.clone())
}

/// [`stage_emulator_path`], falling back to `bin` with a note on stderr (once).
fn emulator_launch_path(bin: &Path) -> PathBuf {
    #[cfg(unix)]
    match stage_emulator_path(bin) {
        Ok(p) => p,
        Err(e) => {
            static NOTED: std::sync::Once = std::sync::Once::new();
            NOTED.call_once(|| {
                sim_core::serve_log::warn(
                    "sim_android",
                    &format!(
                        "simee: starting {} as is ({e}): a stock emulator run with -grpc removes its advertisement until simee restores it",
                        bin.display()
                    ),
                )
            });
            bin.to_path_buf()
        }
    }
    #[cfg(not(unix))]
    stage_emulator_copy(bin).unwrap_or_else(|e| {
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| {
            sim_core::serve_log::warn(
                "sim_android",
                &format!(
                    "simee: starting {} as is ({e}): a stock emulator run with -grpc removes its advertisement until simee restores it",
                    bin.display()
                ),
            )
        });
        bin.to_path_buf()
    })
}

/// The note to print when `emu` is older than the newest source in `checkout` that builds it
/// (`apps/emu`, `crates/emu-*`, `crates/sim-core`), `None` when it is current or can't be told.
fn stale_note(emu: &Path, checkout: &Path) -> Option<String> {
    let built = std::fs::metadata(emu).and_then(|m| m.modified()).ok()?;
    let mut newest = None;
    let mut roots = vec![checkout.join("apps/emu/src"), checkout.join("crates/sim-core/src")];
    roots.extend(
        std::fs::read_dir(checkout.join("crates"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("emu-")).then(|| e.path().join("src"))),
    );
    while let Some(dir) = roots.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                roots.push(e.path());
            } else if let Ok(t) = meta.modified() {
                newest = newest.max(Some(t));
            }
        }
    }
    (newest? > built).then(|| {
        format!(
            "simee: {} is older than its sources; rebuild it with `cargo build --release -p simee-emu` (SIMEE_EMU picks another binary)",
            emu.display()
        )
    })
}

/// The most [`Device::check_launch`]'s dry run may take: it reads the AVD's config and stats its
/// image's files, well under a second.
const LAUNCH_CHECK_WAIT: Duration = Duration::from_secs(30);

/// Runs `cmd` (an emu dry run) to its end within `wait`: `Err` with its last line on stderr when it
/// fails, can't start or runs past `wait` (then it is killed).
fn launch_check(mut cmd: Command, wait: Duration) -> Result<(), String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child =
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("starting {program}: {e}"))?;
    // The dry run says little; reading stderr on its own thread keeps a full pipe from stalling it.
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(s) = stderr.as_mut() {
            let _ = std::io::Read::read_to_string(s, &mut text);
        }
        text
    });
    let deadline = Instant::now() + wait;
    let pace = sim_core::child_wait::Pace::new(Duration::from_millis(20));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => pace.rest(),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} -dry-run took more than {} s", wait.as_secs()));
            }
            Err(e) => return Err(format!("waiting for {program}: {e}")),
        }
    };
    let text = reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let last = sim_core::emu_flags::flag_error_line(&text)
        .unwrap_or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(""))
        .trim();
    Err(if last.is_empty() { format!("{program} -dry-run exited ({status})") } else { last.to_owned() })
}

/// How long [`Device::rotate`] waits for the guest to follow the turn before it says it stayed:
/// the guest's orientation listener settles on the new gravity first (a fraction of a second),
/// slower on a busy host.
pub const ROTATE_SETTLE: Duration = Duration::from_secs(3);
const ROTATE_POLL: Duration = Duration::from_millis(200);
/// The most the read before the turn may take (within [`ROTATE_SETTLE`]): it delays the turn itself.
const ROTATE_BEFORE: Duration = Duration::from_secs(1);
/// The longest a fold waits for emu to show the guest's new layout (`Device::fold_shown`): emu's
/// own wait for the guest's new size (`VIEW_WAIT`, 3 s, after which it shows the view anyway),
/// then the guest's display change (at most 1 s, `sim_core::fold::SETTLE_NS`), and a second more.
pub const FOLD_SETTLE: Duration = Duration::from_secs(5);
/// How often a fold asks emu whether the new layout is on screen: one console round trip.
const FOLD_POLL: Duration = Duration::from_millis(50);
/// emu's flag for a virtio-balloon (#2719): free page reporting from boot, its driver loaded at
/// first stage from the image's own modules (no root), and `memory` able to inflate it.
pub const BALLOON_FLAG: &str = "-balloon";
/// How long `memory` waits for the balloon's driver it just loaded to start the device (the probe
/// takes milliseconds; the rest covers a loaded host).
pub const BALLOON_START: Duration = Duration::from_secs(3);

/// What a [`Device::rotate`] did to the guest's display.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rotated {
    /// The guest's display rotation after it (as screenshots and touches follow it); None when
    /// it couldn't be read (no adb), or the guest's window manager didn't answer within the wait.
    pub rotation: Option<Rotation>,
    /// Why the guest didn't turn: "the guest stayed upright: the app in front (`<package>`)
    /// doesn't rotate". None when it turned or couldn't be read.
    pub note: Option<String>,
}

/// A file emu writes a screenshot to, removed on every path out, a panic included.
struct Scratch(PathBuf);

impl Scratch {
    /// A new name each time: calls can run at once on one device.
    fn new(udid: &str, extension: &str) -> Self {
        static SHOTS: AtomicU64 = AtomicU64::new(0);
        let n = SHOTS.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("sim-android-{}-{udid}-{n}.{extension}", std::process::id())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The screen's size and the picture's in emu's reply to a shaped `screenshot`:
/// `<path> (1080x2400, frame 7, image 540x1200)`.
fn shot_sizes(reply: &str) -> Option<((u32, u32), (u32, u32))> {
    let size = |s: &str| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    let (_, facts) = reply.trim_end().strip_suffix(')')?.rsplit_once('(')?;
    let mut facts = facts.split(", ");
    Some((size(facts.next()?)?, size(facts.nth(1)?.strip_prefix("image ")?)?))
}

/// A running device's screen, for a screenshot ([`Device::screenshot_for`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Capture {
    /// The pixels, which emu may have shrunk.
    pub frame: Frame,
    /// The screen's own width and height.
    pub screen: (u32, u32),
    /// What is left to do to `frame`.
    pub shape: Shape,
}

/// A screenshot emu resized and encoded ([`Device::screenshot_encoded`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Encoded {
    /// The screen's own width and height.
    pub screen: (u32, u32),
    /// The picture's.
    pub image: (u32, u32),
    /// The file, in the shape's format.
    pub bytes: Vec<u8>,
}

/// One AVD, running or not.
#[derive(Clone, Debug)]
pub struct Device {
    pub info: DeviceInfo,
    /// `None` when its config or system image can't be read.
    pub avd: Option<Avd>,
    /// Why `avd` is `None` when its directory was found: the loader's own message.
    pub load_error: Option<String>,
    pub running: Option<Running>,
}

/// Why simee's `emu` can't boot a guest of this kind on host `os`/`arch`, or `None` when it can:
/// Hypervisor.framework (Apple silicon) and KVM (arm64 Linux) run arm64 guests, software mode
/// (x86_64 Linux) runs x86_64 guests, and API 28 and older images don't run on emu at all.
fn boot_blocker(os: &str, arch: &str, x86_guest: bool, api: Option<u32>) -> Option<String> {
    if let Some(api @ ..=28) = api {
        return Some(format!("emu runs API 29 and newer images, and this one is API {api}"));
    }
    match (os, arch, x86_guest) {
        ("macos" | "linux", "aarch64", false) | ("linux", "x86_64", true) => None,
        (_, _, true) => Some(format!("x86_64 images run in simee only on an x86_64 Linux host, not {os} on {arch}")),
        (_, _, false) => Some(format!("arm64 images run in simee only on Apple silicon or an arm64 Linux host, not {os} on {arch}")),
    }
}

/// [`boot_blocker`] with the fix when there is one: the `emu -provision` that fetches an image of
/// the same API level and tag that this host runs. `named` is the image's own API level and tag as
/// its package has them (`36.1`, `google_apis`): a minor release is a package of its own.
///
/// `allow_old` is `EMU_ALLOW_OLD_IMAGES=1`: emu then boots API 28 and older images, so the level
/// alone blocks nothing.
fn boot_blocker_with_fix(
    os: &str,
    arch: &str,
    x86_guest: bool,
    api: Option<u32>,
    named: Option<(&str, &str)>,
    allow_old: bool,
) -> Option<String> {
    let why = boot_blocker(os, arch, x86_guest, api.filter(|_| !allow_old))?;
    let abi = match (os, arch) {
        ("macos" | "linux", "aarch64") => "arm64-v8a",
        ("linux", "x86_64") => "x86_64",
        _ => return Some(why),
    };
    match api {
        Some(major @ 29..) => {
            let (api, tag) = named.map_or_else(|| (major.to_string(), "google_apis"), |(api, tag)| (api.to_owned(), tag));
            Some(format!("{why}; `emu -provision {api} -tag {tag} -abi {abi}` tries to fetch one that runs here (if Google publishes it)"))
        }
        _ => Some(why),
    }
}

/// The boots ([`Device::boot_key`]) whose guest this process has run
/// [`emu_proto::memory::LOAD_DRIVER`] on, and so set the reporting order of.
fn ordered_boots() -> std::sync::MutexGuard<'static, Vec<String>> {
    static BOOTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    BOOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A hinge angle the emulator's sensor takes: 0 to 360 degrees. Pure, so a call can be refused
/// before it reaches a device.
pub fn check_hinge_angle(angle: f32) -> Result<(), String> {
    if (0.0..=360.0).contains(&angle) { Ok(()) } else { Err(format!("hinge angle {angle} is outside 0-360")) }
}

impl Device {
    /// Why simee's `emu` can't boot this device on this host (its image's architecture or API
    /// level against the host's); `None` when it can, or when its image can't be read (the boot
    /// says that).
    pub fn boot_blocker(&self) -> Option<String> {
        let avd = self.avd.as_ref()?;
        let named = avd.sysdir.parent().and_then(|tag| {
            let platform = tag.parent()?.file_name()?.to_str()?;
            Some((platform.strip_prefix("android-")?, tag.file_name()?.to_str()?))
        });
        // The same test emu's `allow_old_images` makes.
        let allow_old = std::env::var("EMU_ALLOW_OLD_IMAGES").is_ok_and(|v| v == "1");
        boot_blocker_with_fix(std::env::consts::OS, std::env::consts::ARCH, avd.is_x86_64(), avd.api_level(), named, allow_old)
    }

    fn running(&self) -> Result<&Running, String> {
        self.running.as_ref().ok_or_else(|| format!("{} isn't running; boot it first", self.info.name))
    }

    /// simee's state directory beside the AVD (`<avd>/simee/`), where its camera and device links
    /// live; `None` when its config can't be read.
    pub fn state_dir(&self) -> Option<PathBuf> {
        self.avd.as_ref().map(|a| emu_avd::state_dir(&a.dir))
    }

    /// Whether it is a pair of Android XR glasses (an `ai-glasses` system image), not a headset.
    pub fn is_glasses(&self) -> bool {
        self.avd.as_ref().is_some_and(|a| a.image_tags().split(',').any(|t| sim_core::form_factor::is_glasses_tag(t.trim())))
    }

    /// The running instance, for what only simee's `emu` offers (`what`: the display socket,
    /// simee's console commands). A device the stock emulator runs gets a clear refusal.
    fn running_simee(&self, what: &str) -> Result<&Running, String> {
        let r = self.running()?;
        if r.simee {
            Ok(r)
        } else {
            Err(format!(
                "{} is running under the stock emulator ({}, PID {}); {what} needs simee's emu. Shut it down and boot it with `simee boot {}`",
                self.info.name,
                r.serial(),
                r.pid,
                self.info.udid
            ))
        }
    }

    fn avd(&self) -> Result<&Avd, String> {
        self.avd.as_ref().ok_or_else(|| match &self.load_error {
            Some(why) => format!("{}: its config or system image can't be read: {why}", self.info.name),
            None => format!("{}: its config or system image can't be read", self.info.name),
        })
    }

    /// The form factor profile (screen, shape, fold, inputs).
    pub fn profile(&self) -> Result<Profile, String> {
        Ok(self.avd()?.profile())
    }

    /// What its AVD tells its 3D body: its profile and its own hinge (an unlisted foldable folds
    /// the way `hw.sensor.hinge.*` says). Read through [`sim_body::body::for_listed`], by the
    /// desktop's 3D view and `device_finish` alike (#1515).
    pub fn body_live(&self) -> Result<sim_body::body::Live, String> {
        let avd = self.avd()?;
        let hinge = sim_core::fold::Hinge::from_config(|k| avd.get(k).map(str::to_owned));
        Ok(sim_body::body::Live { profile: avd.profile(), hinge })
    }

    /// Sends console commands in one session; returns the reply lines.
    pub fn console(&self, commands: &[String]) -> Result<Vec<String>, String> {
        console::send(self.running()?.console_port, commands)
    }

    /// The disks whose writes wait because the host has no space left (#5615). None on the stock
    /// emulator, which says nothing of it, and on an emu from before `disk status`.
    pub fn disk_waits(&self) -> Vec<sim_core::disk_wait::DiskWait> {
        let Some(r) = self.running.as_ref().filter(|r| r.simee) else { return Vec::new() };
        let lines = console::send(r.console_port, &["disk status".to_owned()]).unwrap_or_default();
        lines.iter().filter_map(|l| sim_core::disk_wait::DiskWait::from_line(l)).collect()
    }

    /// Saves, loads or deletes a snapshot of the whole machine through the stock emulator's
    /// console (`verb`: save, load or delete), waiting up to `timeout`. simee's emu can't yet (#173).
    pub fn vm_snapshot(&self, verb: &str, name: &str, timeout: Duration) -> Result<(), String> {
        let r = self.running()?;
        if r.simee {
            return Err(format!("{} runs in simee's emulator, which can't snapshot the whole machine yet (#173)", self.info.name));
        }
        console::send_within(r.console_port, &[format!("avd snapshot {verb} {name}")], timeout).map(drop)
    }

    /// A reader of how many frames the guest has posted since emu started (`wait_idle`'s native
    /// path, #2448): one console session kept open, each read its bare `frames`, nothing in the
    /// guest. Only simee's emu counts them.
    pub fn frame_counter(&self) -> Result<FrameCounter, String> {
        let port = self.running_simee("the frame counter")?.console_port;
        Ok(FrameCounter(console::Session::open(port)?))
    }

    /// The frame monitor's rollup over the last `window_s` seconds (#665): emu stamps every frame
    /// the guest posts on the host's clock, and its console's `frames stats` reads them back. No
    /// adb and nothing in the guest. The stock emulator keeps no such counters.
    pub fn frame_rollup(&self, window_s: f64) -> Result<sim_trace::frames::Rollup, String> {
        let port = self.running_simee("the frame monitor")?.console_port;
        let lines = console::send(port, &[format!("frames stats {window_s}")])?;
        let line = lines.first().ok_or("emu's `frames stats` answered nothing")?;
        // An emu from before the monitor answers `frames stats` with the bare frame count.
        if line.trim().parse::<u64>().is_ok() {
            return Err(format!("{}'s emu predates the frame monitor: boot it with this build's emu", self.info.name));
        }
        sim_trace::frames::Rollup::parse_line(line)
    }

    /// The device's memory as emu sees it (#776): the emu process's resident memory and, when
    /// emu runs with `-balloon`, the balloon's size and target and the guest's free, available
    /// and total memory. `target_mib` first asks the balloon to hold that much (0 lets it all
    /// go). The console's `memory`; the stock emulator has no such command.
    ///
    /// A balloon still waiting for its driver gets one (#914): stock images never load
    /// `virtio_balloon` themselves, so this loads it over adb as root
    /// ([`emu_proto::memory::LOAD_DRIVER`]) once the guest has booted, and waits up to
    /// [`BALLOON_START`] for the driver to start the device. A guest that can't load it (no root
    /// shell, no module) reports `no_driver` rather than waiting for good. A balloon that is
    /// active already gets the same command once per boot, for the reporting order (#997).
    pub fn memory(&self, android: &Android, target_mib: Option<u64>) -> Result<emu_proto::memory::Report, String> {
        use emu_proto::memory::{Balloon, DriverLoad, LOAD_DRIVER};
        let command = match target_mib {
            Some(mib) => emu_proto::memory::target_command(mib)?,
            None => "memory".to_owned(),
        };
        let mut report = self.memory_report(command)?;
        match report.balloon {
            Balloon::Waiting => {}
            // A driver bound before this boot's first look (loaded by the image or an earlier
            // simee) still gets the reporting order, once per boot.
            Balloon::Active => {
                if let Some(key) = self.boot_key().filter(|k| !ordered_boots().contains(k))
                    && let Ok(adb) = self.adb(android)
                    && adb.run(&["shell", LOAD_DRIVER], adb.deadlines.query).is_ok_and(|(_, out)| DriverLoad::parse(&out).is_some())
                {
                    ordered_boots().push(key);
                }
                return Ok(report);
            }
            _ => return Ok(report),
        }
        let Ok(adb) = self.adb(android) else { return Ok(report) };
        let Ok((_, out)) = adb.run(&["shell", LOAD_DRIVER], adb.deadlines.query) else { return Ok(report) };
        if let (Some(key), Some(DriverLoad::Bound | DriverLoad::Loaded)) = (self.boot_key(), DriverLoad::parse(&out)) {
            ordered_boots().push(key);
        }
        match DriverLoad::parse(&out) {
            Some(load) if load.should_poll() => {
                let deadline = Instant::now() + BALLOON_START;
                while report.balloon == Balloon::Waiting && Instant::now() < deadline {
                    sleep(Duration::from_millis(100));
                    report = self.memory_report("memory".to_owned())?;
                }
            }
            Some(load) => report.balloon = load.waiting_balloon(),
            None => {}
        }
        Ok(report)
    }

    /// Names this boot of the device: its emu process, ports and AVD.
    fn boot_key(&self) -> Option<String> {
        Some(format!("{:?}", self.running().ok()?))
    }

    /// One console `memory` (or `memory target`) and its report.
    fn memory_report(&self, command: String) -> Result<emu_proto::memory::Report, String> {
        let port = self.running_simee("the memory report")?.console_port;
        let lines = console::send(port, &[command]).map_err(|e| {
            if e.contains("'memory' is not implemented") {
                format!("{}'s emu predates the memory report: boot it with this build's emu", self.info.name)
            } else {
                e
            }
        })?;
        let line = lines.first().ok_or("emu's `memory` answered nothing")?;
        emu_proto::memory::Report::parse_line(line)
    }

    /// Screen size in pixels (the AVD's LCD).
    pub fn screen_size(&self) -> Result<(u32, u32), String> {
        let (w, h, _) = self.avd()?.lcd();
        Ok((w, h))
    }

    /// How often a gesture moves the finger: once a frame of the AVD's display (`hw.lcd.vsync`), and at 60 Hz or below, or on a device
    /// with no AVD, as on a 60 Hz one. A drag is drawn no more often than the finger moves.
    pub fn touch_step(&self) -> Duration {
        touch_step(self.avd.as_ref().map_or(60, Avd::vsync_hz))
    }

    /// The display's refresh rate, the AVD's (`hw.lcd.vsync`); `None` for a device with no AVD.
    pub fn refresh_hz(&self) -> Option<f64> {
        self.avd.as_ref().map(|a| f64::from(a.vsync_hz()))
    }

    /// The size the guest lays out for, which [`play`](Self::play) and [`touch`](Self::touch)
    /// points are in, turned as the guest rotated its display (a phone in landscape: 2400x1080,
    /// as screenshots, `adb screencap` and uiautomator's bounds are then): the LCD, except on a
    /// folded foldable under simee, whose guest lays out for its outer screen (a Pixel Fold's
    /// 1080x2092, as uiautomator's bounds are).
    pub fn layout_size(&self) -> Result<(u32, u32), String> {
        match self.folded_view()? {
            Some((s, turn)) => Ok(turn.turned((s.width, s.height))),
            None => Ok(self.rotation()?.turned(self.screen_size()?)),
        }
    }

    /// How far the running device's guest rotated its display (emu's `rotation`, from what the
    /// guest logs as it rotates, not the accelerometer it may not follow): simee's screenshots,
    /// frames and touches are turned by this much, as `adb screencap` and uiautomator's bounds
    /// are. Upright unless it runs under simee (or under an emu that predates it).
    pub fn rotation(&self) -> Result<Rotation, String> {
        if !self.running.as_ref().is_some_and(|r| r.simee) {
            return Ok(Rotation::Deg0);
        }
        Ok(display_rotation(&self.console(&["rotation".into()])?))
    }

    /// A folded foldable's hinge under simee, whose frames (the display socket, screenshots) show
    /// only the outer screen's region of the scanout (949x1840 of a Pixel Fold's 2208x1840) while
    /// the guest lays out for the outer screen's own size, and how far its display is turned (in
    /// the same console session): None for every other device, and without asking the emulator
    /// unless the device is a foldable.
    fn folded_view(&self) -> Result<Option<(sim_core::fold::FoldState, Rotation)>, String> {
        let foldable = self.info.kind().is_some_and(|k| k.accepts(InputMethod::Hinge));
        if !foldable || !self.running.as_ref().is_some_and(|r| r.simee) {
            return Ok(None);
        }
        let lines = self.console(&["fold status".into(), "rotation".into()])?;
        Ok(sim_core::fold::FoldState::parse(&lines).filter(|s| s.folded).map(|s| (s, display_rotation(&lines))))
    }

    /// `point` in the guest's layout on the display socket's frames (see [`Device::layout_size`]),
    /// which emu turns onto the panel itself.
    fn to_view(view: Option<&(sim_core::fold::FoldState, Rotation)>, x: f64, y: f64) -> (f32, f32) {
        let (x, y) = view.map_or((x, y), |(s, turn)| s.guest_to_turned_view((x, y), *turn));
        (x as f32, y as f32)
    }

    /// Starts `emu` for this AVD (unless it's running) and waits until it has booted: until
    /// `sys.boot_completed` is 1 when adb is available, else until the display has a frame.
    /// The emulator's own output goes to `<avd>/simee/emu.log`. With `audio` the device plays
    /// on the host's default output; without it (what tools and farms want) it is silent
    /// (`-no-audio`) and opens no host audio device. emu's gRPC service (stock's audio methods,
    /// what AutoMobile's audio tools use) stays off unless the caller asks with
    /// `SIMEE_EMU_GRPC=1` ([`emu_avd::GRPC_VAR`]) in its environment, which the launch passes on.
    pub fn boot(&self, android: &Android, timeout: Duration, audio: bool) -> Result<(), String> {
        self.boot_asking(android, timeout, audio, &|| Ok(())).map(drop)
    }

    /// [`boot`](Self::boot), with `launching` asked just before it launches an emulator for this
    /// AVD, which none runs at that instant (read then, not when this `Device` was read): `Err`
    /// launches none and is the boot's error. An AVD running or starting already (another
    /// caller's) is waited on without asking, so a yes means this boot started it. `Some(note)`
    /// when the booted device showed an "isn't responding" dialog that the boot waited out
    /// ([`settle::wait_out_anr`]); one still up after [`settle::BOOT_ANR_WAIT`] is the boot's error.
    pub fn boot_asking(
        &self,
        android: &Android,
        timeout: Duration,
        audio: bool,
        launching: &dyn Fn() -> Result<(), String>,
    ) -> Result<Option<String>, String> {
        self.boot_asking_with(android, timeout, audio, &[], launching)
    }

    /// [`boot_asking`](Self::boot_asking) with `flags` added to emu's command line when it
    /// launches one ([`BALLOON_FLAG`]); an emulator running already keeps the flags it has.
    pub fn boot_asking_with(
        &self,
        android: &Android,
        timeout: Duration,
        audio: bool,
        flags: &[&str],
        launching: &dyn Fn() -> Result<(), String>,
    ) -> Result<Option<String>, String> {
        self.boot_canceling(android, timeout, audio, flags, launching, &|| None)
    }

    /// [`boot_asking_with`](Self::boot_asking_with), with `undo` asked while it waits: once it says so, the
    /// emulator this boot launched is stopped or left to run, and the wait ends with an error.
    pub fn boot_canceling(
        &self,
        android: &Android,
        timeout: Duration,
        audio: bool,
        flags: &[&str],
        launching: &dyn Fn() -> Result<(), String>,
        undo: &dyn Fn() -> Option<Undo>,
    ) -> Result<Option<String>, String> {
        let now = self.live(android);
        let d = now.as_ref().unwrap_or(self);
        // emu picks the port itself (the lowest free pair in the configured range, `SIMEE_EMU_PORTS`),
        // so a range that can't be read is refused here, before it launches anything.
        let launching = || check_emu().and_then(|()| emu_avd::emu_ports().map(|_| ())).and_then(|()| launching());
        let command = || {
            let mut cmd = d.launch_command(None, audio);
            cmd.args(flags);
            cmd
        };
        d.boot_launching(android, timeout, command, &launching, undo)
    }

    /// [`boot`](Self::boot), silent, on console port `port` (else emu picks the first free pair)
    /// with `flags` added to emu's command line: `-debug-boot` for [`wear_debug`]'s setup boot.
    pub fn boot_with_flags(&self, android: &Android, timeout: Duration, port: Option<u16>, flags: &[&str]) -> Result<(), String> {
        let launching = || check_emu().and_then(|()| emu_avd::emu_ports().map(|_| ()));
        let command = || {
            let mut cmd = self.launch_command(port, false);
            cmd.args(flags);
            cmd
        };
        self.boot_launching(android, timeout, command, &launching, &|| None).map(drop)
    }

    /// Whether emu would start this AVD as [`Device::boot_with_flags`] would with `port` and
    /// `flags`: the same command line with `-dry-run`, which runs emu's own parser on it and checks
    /// the image's files without booting or touching anything. `Err` is emu's last line on stderr.
    /// Asked before a running instance is stopped to be started again (#1265).
    pub fn check_launch(&self, port: Option<u16>, flags: &[&str]) -> Result<(), String> {
        let mut cmd = self.launch_command(port, false);
        cmd.arg("-dry-run").args(flags);
        launch_check(cmd, LAUNCH_CHECK_WAIT)
    }

    /// This AVD as it runs now, when this `Device` (read earlier) says it isn't running but an
    /// emulator, another caller's, has started it since; `None` otherwise.
    fn live(&self, android: &Android) -> Option<Device> {
        let r = self.running.is_none().then(|| android.running_of(&self.info.udid)).flatten()?;
        Some(Device { running: Some(r), ..self.clone() })
    }

    /// The command that starts `emu` for this AVD, on console port `port` if given (else emu
    /// picks the first free pair), silent unless `audio`.
    fn launch_command(&self, port: Option<u16>, audio: bool) -> Command {
        let bin = emu_binary();
        let signer = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/sign-run.sh");
        // emu runs from a path containing `emulator` (#984): sign-run.sh signs `bin` and then
        // links it there (signing replaces the file, so the link comes after); started directly,
        // it is linked here.
        let mut cmd = if cfg!(target_os = "macos") && signer.is_file() {
            let mut c = Command::new(signer);
            c.arg(&bin);
            c
        } else {
            Command::new(emulator_launch_path(&bin))
        };
        cmd.args(["-avd", &self.info.udid, "-no-boot-anim"]);
        // Only a project file the caller named (`-project-file`) pins settings, never one at this process's directory.
        cmd.env(sim_core::android_pins::LOOKUP_VAR, "off");
        if !audio {
            cmd.arg("-no-audio");
        }
        // The guest's logcat, for the desktop's panel and anyone debugging a boot: the console
        // is quiet now, and logcat over hvc1 is the cheap stream.
        if let Some(avd) = &self.avd {
            cmd.args(["-logcat", LOGCAT_FILTER, "-logcat-output"]).arg(emu_avd::state_dir(&avd.dir).join(LOGCAT_FILE));
        }
        if let Some(port) = port {
            cmd.args(["-port", &port.to_string()]);
        }
        // The range a desktop setting configured reaches emu too (the variable is inherited as is).
        if let Ok(Some(range)) = emu_avd::configured_ports() {
            cmd.env(emu_avd::PORTS_VAR, format!("{}-{}", range.start(), range.end()));
        }
        // The cameras simee linked (`camera_link`, `boot` with `camera_back`): they win over
        // config.ini, so they come back on every boot.
        if let Some(avd) = &self.avd {
            for warning in saved_cameras_warnings(&avd.dir) {
                sim_core::serve_log::warn("sim_android", &warning);
            }
            for (facing, source) in saved_cameras(&avd.dir) {
                cmd.arg(format!("-camera-{facing}")).arg(camera_arg(&avd.dir, &facing, &source));
            }
        }
        cmd
    }

    /// How [`Android::boot_many`] starts a device on `port`. A farm stays silent (N devices would
    /// open N host audio streams), and its sensors send on enable and change, not every
    /// `set-delay` tick (`-sensors-on-change`, #2722): an idle device's sensor feed then costs no
    /// host wakeups. emu keeps stock's every-tick feed below API 31, whose sensors HAL needs it;
    /// a lone `boot` keeps stock's feed everywhere.
    fn farm_launch_command(&self, port: u16, flags: &[&str]) -> Command {
        let mut cmd = self.launch_command(Some(port), false);
        cmd.arg("-sensors-on-change");
        cmd.args(flags);
        cmd
    }

    /// [`boot_launching`](Self::boot_launching) asking nothing.
    #[cfg(all(test, unix))]
    fn boot_with(&self, android: &Android, timeout: Duration, cmd: Command) -> Result<Option<String>, String> {
        self.boot_launching(android, timeout, || cmd, &|| Ok(()), &|| None)
    }

    /// [`boot_asking`](Self::boot_asking) with the launch command given, built only for a launch
    /// (its stdout and stderr are replaced by the log). Boot is detected from emu's own `emu: boot
    /// completed in X s` line, tailed in the log from where this launch began: no process per
    /// poll, and the lag is one poll (50 ms). adb is the fallback for an emulator that never prints
    /// it (the stock one, an older emu), consulted every [`ADB_FALLBACK`] and once more to confirm
    /// after the line appears. A child that exits fails the wait at once instead of at the timeout.
    fn boot_launching(
        &self,
        android: &Android,
        timeout: Duration,
        cmd: impl FnOnce() -> Command,
        launching: &dyn Fn() -> Result<(), String>,
        undo: &dyn Fn() -> Option<Undo>,
    ) -> Result<Option<String>, String> {
        let avd = self.avd()?;
        let deadline = crate::clock::now(crate::clock::Scope::Wait) + timeout;
        let log_dir = emu_avd::state_dir(&avd.dir);
        let log_path = log_dir.join("emu.log");
        let watch = android.watch(&self.info.udid, log_dir.clone());
        let mut cmd = Some(cmd);
        let software = std::cell::Cell::new(None);
        let mut launch = || -> Result<(std::process::Child, LogTail), String> {
            let cmd = cmd.take().ok_or("this boot launched its emulator already")?;
            launching()?;
            emu_avd::private::private_dir(&log_dir).map_err(|e| format!("{}: {e}", log_dir.display()))?;
            watch.left_behind();
            let log = emu_avd::private::private_file(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
            // Truncated just now: this launch's output starts at offset 0.
            let tail = LogTail::new(&log_path);
            let err = log.try_clone().map_err(|e| e.to_string())?;
            let mut cmd = cmd();
            let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            software.set(Some(software_mode_with(&args)));
            sim_core::hostfs::own_console_group(&mut cmd);
            let spawned = cmd.stdin(Stdio::null()).stdout(log).stderr(err).spawn();
            Ok((spawned.map_err(|e| format!("starting {}: {e}", cmd.get_program().to_string_lossy()))?, tail))
        };
        let (mut child, mut tail) = match self.running {
            None => launch().map(|(c, t)| (Some(c), Some(t)))?,
            Some(_) => (None, None),
        };
        let adb = android.adb();
        let find = || android.running().into_iter().find(|r| r.avd_name == self.info.udid);
        let mut printed = false;
        // adb's last failure, how many hard ones in a row, and whether the console stands in.
        let mut adb_seen = AdbSeen::default();
        let mut console_instead = false;
        // Our own launch is watched through its log: adb is only the slow fallback. An emulator
        // already running has no log tailed from its start, so adb answers at once; its log is
        // read only when it is this run's (see `earlier_log` below).
        let mut slow = tail.is_some();
        #[cfg(test)]
        let adb_fallback = TEST_ADB_FALLBACK.get().unwrap_or(ADB_FALLBACK);
        #[cfg(not(test))]
        let adb_fallback = ADB_FALLBACK;
        let mut next_check = if slow { Instant::now() + adb_fallback } else { Instant::now() };
        // An emulator simee launched earlier is read from its log's start, but only when the log
        // is that run's: simee's emu writes it, and it stays behind after a stop. The stock
        // emulator, an emu started by hand, or a log older than the instance's advertisement
        // never count, so only adb can say those booted.
        let mut earlier_log = tail.is_none().then(|| LogTail::new(&log_path));
        let mut logged_boot = false;
        // Whether the emulator found running, not launched here, was heard from.
        let mut answered = false;
        loop {
            if let Some(undo) = undo() {
                let Some(c) = child.take() else {
                    return Err(format!("the boot was canceled; {} was started by another call and left as it was", self.info.name));
                };
                return Err(self.cancel_boot(c, undo, find, &watch));
            }
            // It can have been on its way out: a killed process keeps its PID until the kernel has
            // taken it down, and one told to stop still writes out its disks (#5618).
            if tail.is_none() && self.running.as_ref().is_some_and(|r| !r.alive()) && find().is_none() {
                if answered {
                    return Err(format!("{}'s emulator stopped before it finished booting (log: {})", self.info.name, log_path.display()));
                }
                let (c, t) = launch()?;
                (child, tail, slow, earlier_log) = (Some(c), Some(t), true, None);
                next_check = Instant::now() + adb_fallback;
            }
            if let Some(c) = child.as_mut()
                && let Ok(Some(status)) = c.try_wait()
            {
                let text = std::fs::read_to_string(&log_path).unwrap_or_default();
                let last = sim_core::emu_flags::flag_error_line(&text)
                    .unwrap_or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(""))
                    .to_owned();
                return Err(format!(
                    "emu exited ({status}) before booting: {} (log: {})",
                    sim_core::emu_help::exit_reason(&last),
                    log_path.display()
                ));
            }
            if !printed && tail.as_mut().is_some_and(LogTail::saw_boot) {
                printed = true;
                next_check = Instant::now(); // confirm now
            }
            if Instant::now() >= next_check {
                logged_boot = printed
                    || logged_boot
                    || find().is_some_and(|r| {
                        r.simee
                            && android.running_dir.as_ref().is_some_and(|d| log_is_of_run(&log_path, &d.join(format!("pid_{}.ini", r.pid))))
                    }) && earlier_log.as_mut().is_some_and(LogTail::saw_boot);
                next_check = Instant::now() + if printed || !slow { ADB_RETRY } else { adb_fallback };
                if let Some(r) = find() {
                    let asked = if console_instead { None } else { adb.as_deref() };
                    let seen = probe(&r, asked, ADB_PROBE_LIMIT, logged_boot);
                    // The stock emulator's console isn't asked, so only its guest's answer counts.
                    answered |= matches!(seen, Probe::Waiting) || (r.simee && matches!(seen, Probe::AdbFailed { .. }));
                    match seen {
                        Probe::Booted => {
                            if let Some(c) = child.take() {
                                watch.booted(c.id());
                                reap_when_done(c, watch.clone());
                            }
                            // Booted: one look for an "isn't responding" dialog (#2403), which a starved
                            // first boot can leave over the screen, taking every input.
                            return match asked {
                                Some(adb) => {
                                    let wait = settle::BOOT_ANR_WAIT
                                        .min(deadline.saturating_duration_since(crate::clock::now(crate::clock::Scope::Wait)));
                                    #[cfg(test)]
                                    let poll = TEST_ANR_POLL.get().unwrap_or(settle::BOOT_ANR_POLL);
                                    #[cfg(not(test))]
                                    let poll = settle::BOOT_ANR_POLL;
                                    // A canceled boot waits for no dialog.
                                    settle::wait_out_anr(|| if undo().is_some() { Some(None) } else { anr_dialog(&r, adb) }, wait, poll)
                                }
                                None => Ok(None),
                            };
                        }
                        Probe::Waiting => adb_seen.see(None, false),
                        // adb wasn't asked: what it last said (and its failure streak) stands.
                        Probe::NotAsked => {}
                        Probe::AdbFailed { line, hard } => {
                            adb_seen.see(Some(line), hard);
                            // A broken adb says nothing about the guest: judge a guest simee runs
                            // by its display, and say why in the timeout if that never settles.
                            console_instead = r.simee && adb_seen.hard_fails >= ADB_HARD_FAILS;
                        }
                    }
                }
            }
            if crate::clock::now(crate::clock::Scope::Wait) >= deadline {
                crate::clock::expired();
                // Decided before the stop: a reaped emu no longer counts as running.
                let pending = if printed {
                    BootStep::Settle
                } else if find().is_some() {
                    BootStep::Adb
                } else {
                    BootStep::NoConsole
                };
                // A device that failed leaves nothing behind: the emulator this call started is
                // stopped and reaped (no zombie in a long-lived caller), its ports released.
                let stopped = child.as_mut().map(|c| {
                    // Only Windows asks through the console; unix signals and needs no listing.
                    let console = cfg!(windows)
                        .then(find)
                        .flatten()
                        .filter(|r| u32::try_from(r.pid).is_ok_and(|p| p == c.id()))
                        .map(|r| r.console_port);
                    stop_child(c, STOP_GRACE, console)
                });
                let note = match stopped {
                    Some(Ok(())) => "; stopped it",
                    Some(Err(_)) => "; it could not be stopped",
                    None => "",
                };
                let adb_note = match (&adb_seen.failure, adb.as_deref()) {
                    (Some(line), Some(adb)) => adb_report(adb, line),
                    _ => String::new(),
                };
                let text = std::fs::read_to_string(&log_path).unwrap_or_default();
                let software = software.get().unwrap_or_else(software_mode);
                let msg = boot_timeout_message(&self.info.name, timeout, note, &log_path, &text, pending, software);
                // adb's cause belongs on the first line, before the log's tail.
                return Err(match msg.split_once('\n') {
                    Some((head, rest)) => format!("{head}{adb_note}\n{rest}"),
                    None => format!("{msg}{adb_note}"),
                });
            }
            sleep(BOOT_POLL);
        }
    }

    /// Ends the canceled boot of `child`, which hasn't come up: stopped by the PID it was started with within
    /// [`CANCEL_GRACE`], and once its disks are written out if its machine is coming down by then, unless it
    /// is to be left. The boot's error.
    fn cancel_boot(&self, mut child: std::process::Child, undo: Undo, find: impl Fn() -> Option<Running>, watch: &loss::Watch) -> String {
        let (name, pid) = (&self.info.name, child.id());
        let theirs = |r: &Running| u32::try_from(r.pid).is_ok_and(|p| p == pid);
        if undo == Undo::Leave {
            reap_when_done(child, watch.clone());
            return format!("the boot was canceled; {name}'s emulator (PID {pid}) runs on");
        }
        let console = cfg!(windows).then(&find).flatten().filter(theirs).map(|r| r.console_port);
        let writing = || find().filter(theirs).is_some_and(|r| r.writing_out());
        let left = match ask_to_stop(&mut child, CANCEL_GRACE, console) {
            Ok(true) => None,
            Ok(false) => {
                let since = Instant::now();
                while matches!(child.try_wait(), Ok(None)) && writing() && since.elapsed() < WRITE_OUT_WAIT {
                    sleep(SHUTDOWN_POLL);
                }
                // It had its time to quit.
                if matches!(child.try_wait(), Ok(None)) && writing() {
                    Some("it is writing its disks out".to_owned())
                } else {
                    stop_child(&mut child, Duration::ZERO, console).err()
                }
            }
            Err(e) => Some(e),
        };
        match left {
            None => format!("the boot was canceled; {name}'s emulator (PID {pid}) was stopped"),
            Some(why) => {
                reap_when_done(child, watch.clone());
                format!("the boot was canceled; {name}'s emulator (PID {pid}) {MAY_STILL_RUN}: {why}")
            }
        }
    }

    /// Asks the emulator to quit (console `kill`) and waits for it to go.
    pub fn shutdown(&self) -> Result<(), String> {
        let r = self.running()?;
        let stopping = || self.state_dir().iter().for_each(|dir| loss::stopping(dir));
        // Windows has no SIGINT to send another process: the stock emulator gets the console's
        // `kill` too (the session authenticates with the user's console token).
        if r.simee || cfg!(windows) {
            stopping();
            // `kill` closes the session after its reply, so the reply may be cut short.
            let _ = console::send(r.console_port, &["kill".into()]);
        } else {
            // `kill -INT` makes the stock emulator exit cleanly without a console session
            // (which would need its auth token first). The PID came from a lock file, so first
            // confirm it is still a qemu running this AVD: never signal a reused PID.
            if !emu_avd::process_runs_avd(r.pid, &r.avd_name) {
                return Err(format!(
                    "{}: PID {} no longer looks like the stock emulator running it (its command line changed); not signaling it",
                    self.info.name, r.pid
                ));
            }
            stopping();
            Command::new("kill").args(["-INT", &r.pid.to_string()]).status().map_err(|e| format!("kill: {e}"))?;
        }
        let gone = wait_stopped(SHUTDOWN_WAIT, WRITE_OUT_WAIT, SHUTDOWN_POLL, || r.alive(), || r.writing_out());
        gone.map_err(|why| format!("{} is still running after `kill`{why}", self.info.name))
    }

    /// Whether its emulator has ended the machine and is writing the disks out.
    pub fn writing_out(&self) -> bool {
        self.running.as_ref().is_some_and(Running::writing_out)
    }

    /// The current screen's pixels at full resolution: under simee's emu one frame off the display
    /// socket, which is the capture its `screenshot` command encodes; under the stock emulator (or
    /// when the socket gives none), its screenshot, decoded.
    pub fn screenshot(&self) -> Result<Frame, String> {
        // Asked for at any width, emu sends the frame as it is.
        if let Some(Ok(shot)) = self.socket_frame(|| u32::MAX) {
            return Ok(shot.frame);
        }
        let (_, _, png) = self.screenshot_png()?;
        sim_core::frame::decode_png(&png)
    }

    /// The current screen for a screenshot of `shape`. When the size is a whole factor of the
    /// screen's, simee's emu shrinks the frame as [`Shape::pixels`] would have, and only the small
    /// one crosses the socket (#5152).
    pub fn screenshot_for(&self, shape: &Shape) -> Result<Capture, String> {
        // The LCD's own size, which the frame answers with unless the screen is turned or folded.
        let lcd = self.screen_size().ok().filter(|(w, h)| *w > 0 && *h > 0);
        if let Some((w, factor)) = lcd.and_then(|(w, h)| Some((w, shape.whole_factor(w, h)?)))
            && let Some(Ok(Capture { frame, screen, .. })) = self.socket_frame(|| w / factor)
        {
            let size = (frame.width, frame.height);
            if size == screen {
                return Ok(Capture { frame, screen, shape: *shape });
            }
            if shape.whole_factor(screen.0, screen.1).is_some() && size == shape.target(screen.0, screen.1) {
                return Ok(Capture { frame, screen, shape: shape.at_full_size() });
            }
        }
        let frame = self.screenshot()?;
        let screen = (frame.width, frame.height);
        Ok(Capture { frame, screen, shape: *shape })
    }

    /// The current screen at `shape`, resized and encoded by simee's emu from the frame it holds
    /// already, so no pixels leave it (#5152). `None` when somebody else has to do that: the stock
    /// emulator, an emu from before it could, or a shape it doesn't make ([`Shape::to_words`]).
    pub fn screenshot_encoded(&self, shape: &Shape) -> Option<Encoded> {
        self.running.as_ref().filter(|r| r.simee)?;
        let words = shape.to_words()?;
        let scratch = Scratch::new(&self.info.udid, shape.format.name());
        // The console splits its line at spaces.
        let path = scratch.0.to_str().filter(|p| !p.contains(char::is_whitespace))?;
        let reply = self.console(&[format!("screenshot {path} {words}")]).ok()?;
        // An older emu ignores the words and writes a full-size PNG: its reply names no image.
        let (screen, image) = shot_sizes(reply.first()?)?;
        Some(Encoded { screen, image, bytes: std::fs::read(&scratch.0).ok()? })
    }

    /// The newest frame off the display socket, shrunk by emu for `max_width` as `hello` asks.
    /// `None` on a device that isn't running under simee's emu.
    fn socket_frame(&self, max_width: impl FnOnce() -> u32) -> Option<Result<Capture, String>> {
        let avd = self.avd.as_ref().filter(|_| self.running.as_ref().is_some_and(|r| r.simee))?;
        let read = || {
            let mut display = display::Display::connect(&avd.dir)?;
            let mut socket = display.try_clone()?;
            // emu sends the newest frame at once after `hello`; a stalled one mustn't hold the caller.
            emu_avd::display_link::set_read_timeout(&socket, Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
            display.send(&Input::Hello { max_width: max_width() })?;
            let (header, rgba) = display::read_frame(&mut socket).map_err(|e| format!("{}'s display: {e}", self.info.name))?;
            let screen = (header.device_width, header.device_height);
            Ok(Capture { frame: Frame { width: header.width, height: header.height, rgba }, screen, shape: Shape::default() })
        };
        Some(read())
    }

    /// The current screen as the emulator encodes it: width, height and PNG bytes, with no
    /// decode and re-encode on the way.
    pub fn screenshot_png(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let scratch = Scratch::new(&self.info.udid, "png");
        let size = self.screenshot_png_to(&scratch.0);
        let png = std::fs::read(&scratch.0).map_err(|e| format!("{}: {e}", scratch.0.display()));
        let (w, h) = size?;
        Ok((w, h, png?))
    }

    /// Has the emulator write the current screen to `path` as PNG (it runs on this host);
    /// returns the width and height.
    pub fn screenshot_png_to(&self, path: &Path) -> Result<(u32, u32), String> {
        let path = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.console(&[format!("screenshot {}", path.display())])?;
        let mut header = [0u8; 24];
        std::fs::File::open(&path)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut header))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        sim_core::frame::png_size(&header).ok_or_else(|| format!("{} isn't a PNG", path.display()))
    }

    /// The screen at most `long_edge` pixels on its long side, for a thumbnail (#1351). Under
    /// simee's emu it is one frame off the display socket, asked for at about that size so emu
    /// shrinks it and nothing full-size crosses; under the stock emulator, its screenshot shrunk
    /// here. A device that isn't running fails: a thumbnail never boots one.
    pub fn thumbnail(&self, long_edge: u32) -> Result<sim_core::frame::Frame, String> {
        self.running()?;
        let width = || sim_core::pixels::hello_width_for(self.layout_size().unwrap_or((1080, 2400)), long_edge);
        if let Some(frame) = self.socket_frame(width) {
            return Ok(sim_core::thumbnail::shrink(&frame?.frame, long_edge));
        }
        let (_, _, png) = self.screenshot_png()?;
        Ok(sim_core::thumbnail::shrink(&sim_core::frame::decode_png(&png)?, long_edge))
    }

    /// Plays touch samples (pixels of the guest's layout, [`Device::layout_size`]) over one
    /// display connection.
    pub fn play(&self, samples: &[Sample]) -> Result<(), String> {
        let avd = self.touch_screen()?;
        let view = self.folded_view()?;
        let samples = sim_core::gesture::finer(samples, self.touch_step());
        self.with_display(avd, |display| {
            // Against deadlines from the first sample, so send costs and oversleeps don't stretch it.
            let start = Instant::now();
            pace_samples(
                &samples,
                || start.elapsed(),
                sleep,
                |s| {
                    let (x, y) = Self::to_view(view.as_ref(), s.point.x, s.point.y);
                    display.send(&Input::Touch { x, y, phase: s.phase })
                },
            )
        })
    }

    /// Plays frames of 2 to [`sim_core::stream::MAX_TOUCHES`] fingers at once (a pinch, a
    /// multi-finger tap or swipe; #1176), pixels of the guest's layout as [`play`](Self::play)'s,
    /// over the display socket's `touches` lines. Refused before any input on an emu whose display
    /// socket predates them.
    pub fn play_fingers(&self, android: &Android, frames: &[sim_core::multitouch::Frame]) -> Result<(), String> {
        use sim_core::stream::{MAX_TOUCHES, TOUCHES_INPUT_VERSION};
        let avd = self.touch_screen()?;
        let version = android.display_input_version(self.running_simee("several fingers at once")?);
        if version < TOUCHES_INPUT_VERSION {
            return Err(format!(
                "{}'s emu predates several fingers at once (display input {version}, needs {TOUCHES_INPUT_VERSION}): boot it with this build's emu",
                self.info.name
            ));
        }
        if let Some(f) = frames.iter().find(|f| !(2..=MAX_TOUCHES).contains(&f.points.len())) {
            return Err(format!("{} fingers in one frame; the display socket takes 2 to {MAX_TOUCHES}", f.points.len()));
        }
        let view = self.folded_view()?;
        let frames = sim_core::multitouch::finer(frames, self.touch_step());
        self.with_display(avd, |display| {
            let start = Instant::now();
            sim_core::multitouch::pace_frames(
                &frames,
                || start.elapsed(),
                sleep,
                |f| {
                    let points = f.points.iter().map(|p| Self::to_view(view.as_ref(), p.x, p.y)).collect();
                    display.send(&Input::Touches { points, phase: f.phase })
                },
            )
        })
    }

    /// One touch sample at pixels of the guest's layout ([`Device::layout_size`]).
    pub fn touch(&self, x: f64, y: f64, phase: Phase) -> Result<(), String> {
        let avd = self.touch_screen()?;
        let (x, y) = Self::to_view(self.folded_view()?.as_ref(), x, y);
        self.with_display(avd, |d| d.send(&Input::Touch { x, y, phase }))
    }

    /// A touch on the touchpad beside the screen (`hw.touchpad0`: Android XR display glasses), in
    /// touchpad units: `phase` is down, move, up or tap. Through simee's console `touchpad`.
    pub fn touchpad(&self, x: u32, y: u32, phase: &str) -> Result<(), String> {
        self.touchpad_size()?;
        self.running_simee("the touchpad console command")?;
        self.console(&[format!("touchpad {x} {y} {phase}")]).map(drop)
    }

    /// A swipe across the touchpad from `from` to `to` (touchpad units) over about `duration`.
    pub fn touchpad_swipe(&self, from: (u32, u32), to: (u32, u32), duration: Duration) -> Result<(), String> {
        let (w, h) = self.touchpad_size()?;
        if from.0.max(to.0) >= w || from.1.max(to.1) >= h {
            return Err(format!("the touchpad is {w}x{h}"));
        }
        let steps = u32::try_from(duration.as_nanos().div_ceil(self.touch_step().as_nanos())).unwrap_or(u32::MAX).max(10);
        let lerp = |a: u32, b: u32, i: u32| (f64::from(a) + (f64::from(b) - f64::from(a)) * f64::from(i) / f64::from(steps)).round() as u32;
        let mut lines = vec![format!("touchpad {} {} down", from.0, from.1)];
        lines.extend((1..=steps).map(|i| format!("touchpad {} {} move", lerp(from.0, to.0, i), lerp(from.1, to.1, i))));
        lines.push(format!("touchpad {} {} up", to.0, to.1));
        // One console session for the whole swipe, its steps on deadlines.
        let mut session = console::Session::open(self.running_simee("the touchpad console command")?.console_port)?;
        let mut delays = vec![duration / steps; lines.len()];
        delays[0] = Duration::ZERO;
        let start = Instant::now();
        pace(&delays, || start.elapsed(), sleep, |i| session.command(&lines[i]).map(drop))
    }

    /// Stylus samples on the touch screen at pixels of the screen as screenshots show it (turned
    /// with the device), with the codes stock's gRPC `PenEvent` sends, spread over `duration` in
    /// one console session (simee's `pen` command).
    pub fn stylus(&self, samples: &[sim_core::stylus::PenSample], duration: Duration) -> Result<(), String> {
        if samples.iter().any(|s| s.eraser || s.button) && !self.touch_screen()?.stylus() {
            return Err(format!(
                "{} has no stylus device, which the pen's eraser and barrel button need (set hw.stylus=yes in its config.ini and reboot)",
                self.info.name
            ));
        }
        let (w, h) = self.rotation()?.turned(self.screen_size()?);
        if let Some(s) = samples.iter().find(|s| s.x as u32 >= w || s.y as u32 >= h) {
            return Err(format!("({}, {}) is off the {w}x{h} screen", s.x, s.y));
        }
        if samples.is_empty() {
            return Ok(());
        }
        let samples = sim_core::stylus::finer(samples, duration, self.touch_step());
        let lines: Vec<String> = samples.iter().map(sim_core::stylus::PenSample::console).collect();
        let mut session = self.pen_session()?;
        let steps = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        let mut delays = vec![duration / steps; lines.len()];
        delays[0] = Duration::ZERO;
        let start = Instant::now();
        pace(&delays, || start.elapsed(), sleep, |i| session.command(&lines[i]).map(drop))
    }

    /// A console session for `pen` lines (`PenSample::console`), for a caller that sends samples
    /// as they come (the desktop's stylus) and keeps the session open across them.
    pub fn pen_session(&self) -> Result<console::Session, String> {
        console::Session::open(self.running_simee("the pen console command")?.console_port)
    }

    /// The touchpad's size, if the AVD has one.
    fn touchpad_size(&self) -> Result<(u32, u32), String> {
        self.avd()?
            .touchpad()
            .ok_or_else(|| format!("{} has no touchpad (hw.touchpad0; Android XR display glasses have one)", self.info.name))
    }

    /// Runs `f` on this process's connection to the running emulator's display socket, made on
    /// first use and kept: the server reads each connection on its own thread, so input sent
    /// over separate connections (a tap, then the next touch) can reach the guest out of order.
    /// One connection per device keeps it in order, and a touch doesn't pay a connect. A
    /// connection that fails (the emulator restarted) is replaced once.
    fn with_display<T>(&self, avd: &Avd, mut f: impl FnMut(&mut display::Display) -> Result<T, String>) -> Result<T, String> {
        type Slot = std::sync::Arc<std::sync::Mutex<Option<display::Display>>>;
        static DISPLAYS: std::sync::Mutex<Vec<(PathBuf, Slot)>> = std::sync::Mutex::new(Vec::new());
        self.running_simee("input and frames over the display socket")?;
        let path = display::socket(&avd.dir);
        let slot = {
            let mut all = DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
            match all.iter().find(|(p, _)| *p == path) {
                Some((_, slot)) => slot.clone(),
                None => {
                    let slot = Slot::default();
                    all.push((path, slot.clone()));
                    slot
                }
            }
        };
        let mut conn = slot.lock().unwrap_or_else(|e| e.into_inner());
        let mut retried = false;
        loop {
            let d = match conn.as_mut() {
                Some(d) => d,
                None => conn.insert(display::Display::connect(&avd.dir)?),
            };
            match f(d) {
                Err(_) if !retried => {
                    *conn = None;
                    retried = true;
                }
                result => return result,
            }
        }
    }

    /// Whether touch can be played over the display socket (`tap`, `swipe`'s native path): a touch
    /// screen under simee's emu. Looks only, so a refusal lets `auto` fall back before any input.
    pub fn check_display_input(&self) -> Result<(), String> {
        self.check_touch_screen()?;
        self.running_simee("input over the display socket")?;
        // A socket emu couldn't bind (or a wedged emu) leaves no file: `auto` falls back to adb.
        let avd = self.avd()?;
        let socket = display::socket(&avd.dir);
        #[cfg(unix)]
        if !socket.exists() {
            return Err(format!(
                "{} has no display socket at {}{}",
                self.info.name,
                socket.display(),
                emu_avd::display_link::length_note(&socket)
            ));
        }
        let _ = socket;
        Ok(())
    }

    /// Whether the device takes touch at all (an SDK TV's `hw.screen=no-touch` doesn't): the
    /// refusal both paths of `tap` and `swipe` share, so `auto` never turns it into an adb touch.
    pub fn check_touch_screen(&self) -> Result<(), String> {
        self.touch_screen().map(drop)
    }

    /// Whether the console can press hardware buttons (`button`'s native path): the device is
    /// running under simee's emu and the button exists on Android.
    pub fn check_button(&self, button: Button) -> Result<(), String> {
        self.check_console_keys()?;
        button.android_key().map(drop).ok_or_else(|| format!("the {} button doesn't exist on Android", button.as_str()))
    }

    /// Whether keys pressed over the console reach the guest (the native path of `key` and `button`):
    /// under simee's emu they do. The stock emulator's console answers `OK` to `event send EV_KEY`
    /// and passes no key on to an image with `VirtioInput` (#5656), so there it is refused and
    /// `auto` presses them with adb's `input`.
    pub fn check_console_keys(&self) -> Result<(), String> {
        self.key_console().map(drop)
    }

    /// The console port keys go to; refused under the stock emulator ([`Self::check_console_keys`]).
    fn key_console(&self) -> Result<u16, String> {
        let r = self.running()?;
        if r.simee {
            return Ok(r.console_port);
        }
        Err(format!(
            "{} is running under the stock emulator ({}), whose console answers OK to a key and doesn't pass it on; keys go through adb's `input` there (backend auto or stock)",
            self.info.name,
            r.serial()
        ))
    }

    /// Whether the stock emulator runs it, where keys go through adb ([`sim_core::stock_keys`]).
    fn keys_by_adb(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.simee)
    }

    /// Runs [`sim_core::stock_keys`]' `input` commands in one shell. They may type a secret, so they
    /// stay off the host's command line and out of errors.
    fn input_by_adb(&self, android: &Android, lines: &[String]) -> Result<(), String> {
        if lines.is_empty() {
            return Ok(());
        }
        self.adb(android).map_err(|e| format!("keys under the stock emulator need adb: {e}"))?.input_lines(lines)
    }

    /// The AVD, if its screen takes touch (an SDK TV's says `hw.screen=no-touch`).
    fn touch_screen(&self) -> Result<&Avd, String> {
        let avd = self.avd()?;
        if avd.touch_screen() {
            Ok(avd)
        } else {
            Err(format!("{} has no touch screen (hw.screen=no-touch); use button up|down|left|right|select", self.info.name))
        }
    }

    /// Presses or releases a hardware button.
    pub fn button(&self, button: Button, direction: Direction) -> Result<(), String> {
        let key = button.android_key().ok_or_else(|| format!("the {} button doesn't exist on Android", button.as_str()))?;
        console::send(self.key_console()?, &[format!("event send EV_KEY:{key}:{}", u8::from(direction == Direction::Down))]).map(drop)
    }

    /// Presses a hardware button, holds it for `hold`, and releases it, in one console session
    /// (down and up used to be two sessions).
    pub fn press_button(&self, button: Button, hold: Duration) -> Result<(), String> {
        let key = button.android_key().ok_or_else(|| format!("the {} button doesn't exist on Android", button.as_str()))?;
        self.press_key_event(key, hold)
    }

    /// Presses a key by HID usage, holds it for `hold`, and releases it, in one console session;
    /// under the stock emulator as adb's `input keyevent`, with its own short hold.
    pub fn press_key(&self, android: &Android, usage: u32, hold: Duration) -> Result<(), String> {
        if self.keys_by_adb() {
            let code = sim_core::stock_keys::keycode(usage)?;
            return self.input_by_adb(android, &[sim_core::keys::keyevents_command(&[code])]);
        }
        let code = linux_keycode(usage).ok_or_else(|| format!("HID usage {usage:#x} has no Android key"))?;
        self.press_key_event(&code.to_string(), hold)
    }

    fn press_key_event(&self, key: &str, hold: Duration) -> Result<(), String> {
        let (down, up) = (format!("event send EV_KEY:{key}:1"), format!("event send EV_KEY:{key}:0"));
        let port = self.key_console()?;
        if hold.is_zero() {
            return console::send(port, &[down, up]).map(drop);
        }
        let mut session = console::Session::open(port)?;
        session.command(&down)?;
        sleep(hold);
        session.command(&up).map(drop)
    }

    /// Presses Linux key `scancodes` together (#2437): downs in order, held `hold`, ups in
    /// reverse, in one console session paced like typed keys
    /// ([`sim_core::keys::console_presses`]).
    pub fn press_scancodes(&self, scancodes: &[u16], hold: Duration) -> Result<(), String> {
        let (down, up) = sim_core::keys::console_presses(scancodes);
        let mut session = console::Session::open(self.key_console()?)?;
        let mut send = |lines: &[String]| {
            lines.iter().try_for_each(|c| {
                session.command(c)?;
                sleep(textedit::ANDROID_KEY_GAP);
                Ok::<_, String>(())
            })
        };
        let pressed = send(&down);
        if pressed.is_ok() {
            sleep(hold);
        }
        // Released even after a failed down, so no key is left held.
        let released = send(&up);
        pressed.and(released)
    }

    /// Presses or releases a key by HID usage (simee's emu only: adb's `input` has whole presses).
    pub fn key(&self, usage: u32, direction: Direction) -> Result<(), String> {
        let code = linux_keycode(usage).ok_or_else(|| format!("HID usage {usage:#x} has no Android key"))?;
        console::send(self.key_console()?, &[format!("event send EV_KEY:{code}:{}", u8::from(direction == Direction::Down))]).map(drop)
    }

    /// Types text. What the US keyboard has keys for goes as key events, one stroke every
    /// [`textedit::ANDROID_KEY_GAP`] (under the stock emulator as adb's `input text`, #5656); anything else (accents, other scripts, emoji) is pasted: the
    /// clipboard is set to the text byte for byte, emu is asked until the guest has taken it
    /// (`clipboard status` says `delivered`, at most `CLIP_WAIT`), and KEYCODE_PASTE is injected
    /// over adb ([`textedit::android_paste_command`]), which returns once the app has handled it.
    /// The clipboard keeps the pasted text, unless `restore_clipboard`: then the contents from
    /// before are saved first and put back `settle` after the last paste. Returns whether it
    /// restored the clipboard.
    ///
    /// `delivered` means the transport wrote the text into the guest's receive buffers; the agent
    /// reads it a moment later and puts it on the guest clipboard, which the host can't see (the
    /// guest doesn't echo a clip the host set), so Paste waits [`textedit::ANDROID_PASTE_SETTLE`]
    /// first; the input method learns of a paste after it returns, so the next part of the text
    /// waits as long again. Pasting needs simee's emu, adb, and a focused field that takes a paste.
    pub fn type_text(&self, android: &Android, text: &str, restore_clipboard: bool, settle: Duration) -> Result<bool, String> {
        self.type_text_as(android, text, TypeMode::Auto, restore_clipboard, settle)
    }

    /// [`Self::type_text`] with `mode` choosing the way in: `keys` presses every character (a
    /// character with no US key is an error before anything is sent), `paste` pastes all of it,
    /// `auto` presses what the US layout covers and pastes the rest.
    pub fn type_text_as(
        &self,
        android: &Android,
        text: &str,
        mode: TypeMode,
        restore_clipboard: bool,
        settle: Duration,
    ) -> Result<bool, String> {
        self.type_text_within(android, text, mode, restore_clipboard, settle, CLIP_WAIT)
    }

    /// Refuses `text` up front when typing it would paste and pasting can't work here (the stock
    /// emulator, or no adb to press Paste), so a caller can check before it clears the field.
    pub fn check_type(&self, android: &Android, text: &str, mode: TypeMode) -> Result<(), String> {
        if !mode.runs(text).iter().any(|r| matches!(r, Run::Pasted(_))) {
            return Ok(());
        }
        self.running_simee("pasting text")?;
        self.adb(android).map(|_| ()).map_err(|e| format!("pasting text needs adb (to press Paste): {e}"))
    }

    /// Whether the guest's keyboard layout maps Ctrl (not before API 34:
    /// [`sim_core::goldfish::keyboard_has_ctrl`]). The level is the AVD's image's; when that is
    /// unknown, the running guest's `ro.build.version.sdk` over adb; with neither, no Ctrl.
    pub fn api_level(&self, android: &Android) -> Option<u32> {
        self.avd().ok().and_then(|a| a.api_level()).or_else(|| self.adb(android).ok()?.api_level().ok())
    }

    /// Empties the focused field: Ctrl+A, then Delete (`None`: Ctrl+A needs no check); before API
    /// 34, whose keyboard has no Ctrl, the Alt chord of [`textedit::ALL_WITHOUT_CTRL`], then
    /// Backspace ([`textedit::clear_events`]), which a field that keeps no key-extended selection
    /// ignores (#1831). Below API 34 it then reads the focused field back with a uiautomator dump
    /// (`focused_text`) and finishes with [`textedit::clear_rest`]'s line deletes; a field
    /// it can't read (no adb, no dump, a password field) is [`ClearOutcome::Unverified`], whose
    /// warning the caller passes on, as is a [`ClearOutcome::Kept`].
    pub fn clear_text(&self, android: &Android) -> Result<Option<ClearOutcome>, String> {
        // Found on the first read: with Ctrl (API 34+) there is none, and no adb is looked up.
        let adb = std::cell::OnceCell::new();
        let mut read = || {
            adb.get_or_init(|| self.adb(android)).as_ref().map_err(|e| format!("no adb to read it with: {e}")).and_then(Self::focused_text)
        };
        self.clear_text_reading(android, &mut read)
    }

    /// The focused field's text, from a `uiautomator dump` and the input method's EditorInfo
    /// ([`textedit::android_focused_text_command`], [`textedit::focused_text`]): about 2 s on API
    /// 33, which is why only a no-Ctrl `clear` reads it. The dump's file is this call's own.
    ///
    /// While simee's reader runs it holds the device's one UiAutomation connection and a dump is
    /// killed (#4865), so a reader that answers is read instead.
    fn focused_text(adb: &apps::Adb) -> Result<String, String> {
        if let Some(read) = Self::focused_text_by_reader(adb) {
            return read;
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let file = format!("/data/local/tmp/simee-clear-{}-{n}.xml", std::process::id());
        textedit::focused_text(&adb.shell(&textedit::android_focused_text_command(&file), adb.deadlines.query)?)
    }

    /// The focused field's text from the UI server when one runs (none is started); `None` when none
    /// does or its frame names no focused field.
    fn focused_text_by_reader(adb: &apps::Adb) -> Option<Result<String, String>> {
        if !adb.ui_running().unwrap_or(false) {
            return None;
        }
        let frame = adb.ui_connect().and_then(|mut c| c.observe()).ok()?;
        textedit::focused_text_in(&frame)
    }

    /// [`Self::clear_text`], finishing below API 34 with [`textedit::clear_rest`]'s bounded line
    /// deletes, `read` reading the focused field's text back (never called with Ctrl).
    fn clear_text_reading(
        &self,
        android: &Android,
        read: &mut dyn FnMut() -> Result<String, String>,
    ) -> Result<Option<ClearOutcome>, String> {
        // Keys injected by `input` have a Ctrl on every API level.
        let ctrl = self.keys_by_adb() || sim_core::goldfish::keyboard_has_ctrl(self.api_level(android));
        self.key_events(android, &textedit::clear_events(ctrl))?;
        if ctrl {
            return Ok(None);
        }
        textedit::clear_rest(read, || self.key_events(android, &textedit::LINE_DELETE)).map(Some)
    }

    /// Extends the selection in the focused field by `count` steps of `extent` (Shift with the
    /// arrow keys; `all` is Ctrl+A; before API 34 the Alt forms of [`textedit::select_events`]).
    /// With the level unknown the keyboard is taken to have no Ctrl, and a word step says so.
    ///
    /// A Shift left over from typing would cost the selection, so [`textedit::DROP_SHIFT`] goes first
    /// where adb says there is a caret with text before it. `all` needs none: its chord has no Shift,
    /// or arrows before it.
    pub fn select_text(&self, android: &Android, extent: Extent, count: u32) -> Result<(), String> {
        let level = self.api_level(android);
        let events = textedit::select_events(extent, count, self.keys_by_adb() || sim_core::goldfish::keyboard_has_ctrl(level)).map_err(|e| {
            if level.is_some() {
                e
            } else {
                "selecting by word needs Ctrl, and this device's API level couldn't be determined (its image doesn't say and adb didn't answer), so its keyboard is taken to have none; select left or right by characters".into()
            }
        })?;
        sleep(textedit::ANDROID_SELECT_SETTLE);
        if extent != Extent::All && self.caret_past_start(android) {
            self.key_events(android, &textedit::DROP_SHIFT)?;
        }
        self.key_events(android, &events)
    }

    /// [`textedit::caret_past_start`] of the focused field; false with no adb to ask.
    fn caret_past_start(&self, android: &Android) -> bool {
        let read = |adb: apps::Adb| adb.shell(textedit::ANDROID_SELECTION_COMMAND, adb.deadlines.query);
        self.adb(android).and_then(read).is_ok_and(|out| textedit::caret_past_start(&out))
    }

    /// Sends key reports in one console session, one `event send` per report, so a held
    /// modifier stays down across the keys after it; paced like typed keys. Under the stock
    /// emulator they are adb's `input` commands ([`sim_core::stock_keys::events`]).
    fn key_events(&self, android: &Android, events: &[KeyEvent]) -> Result<(), String> {
        if self.keys_by_adb() {
            // Every caller's events are chords (`clear`, `select`).
            if let Some(level) = self.api_level(android).filter(|l| *l < sim_core::stock_keys::CHORD_API) {
                return Err(format!(
                    "selecting text under the stock emulator needs API {} or later (this is {level}): the older `input` presses no key combination, and Ctrl+A would type `a`. Boot it with simee's emu, or clear the field with key presses",
                    sim_core::stock_keys::CHORD_API
                ));
            }
            return self.input_by_adb(android, &sim_core::stock_keys::events(events)?);
        }
        let commands = events
            .iter()
            .map(|e| {
                let code = linux_keycode(e.usage).ok_or_else(|| format!("HID usage {:#x} has no Android key", e.usage))?;
                Ok(format!("event send EV_KEY:{code}:{}", u8::from(e.direction == Direction::Down)))
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.paced(&commands)
    }

    /// Sends `commands` in one console session, each answered before the next, with
    /// [`textedit::ANDROID_KEY_GAP`] after each: a burst written at once loses text in Gboard
    /// (#1410).
    fn paced(&self, commands: &[String]) -> Result<(), String> {
        if commands.is_empty() {
            return Ok(());
        }
        let mut session = console::Session::open(self.key_console()?)?;
        for c in commands {
            session.command(c)?;
            sleep(textedit::ANDROID_KEY_GAP);
        }
        Ok(())
    }

    fn type_text_within(
        &self,
        android: &Android,
        text: &str,
        mode: TypeMode,
        restore_clipboard: bool,
        settle: Duration,
        wait: Duration,
    ) -> Result<bool, String> {
        let runs = mode.runs(text);
        if !runs.iter().any(|r| matches!(r, Run::Pasted(_))) {
            return self.type_keys(android, text).map(|()| false);
        }
        self.running_simee("pasting text")?;
        let adb = self.adb(android).map_err(|e| format!("pasting text needs adb (to press Paste): {e}"))?;
        let saved = if restore_clipboard { Some(self.clipboard_hex()?) } else { None };
        let mut result = Ok(());
        for (done, run) in runs.iter().enumerate() {
            let step = match run {
                Run::Typed(t) => self.type_keys(android, t),
                Run::Pasted(t) => {
                    let hex = paste::hex_encode(t.as_bytes());
                    self.console(&[format!("clipboard set-hex {hex}")])
                        .map_err(|e| self.clipboard_error(e))
                        .and_then(|_| self.await_delivery(wait))
                        .and_then(|()| {
                            // The guest sets its clip, and then its input method sees the paste,
                            // only a moment after each step returns (#1120).
                            sleep(textedit::ANDROID_PASTE_SETTLE);
                            adb.shell(&textedit::android_paste_command(), adb.deadlines.query).map(drop)
                        })
                        .map(|()| {
                            if done + 1 < runs.len() {
                                sleep(textedit::ANDROID_PASTE_SETTLE);
                            }
                        })
                }
            };
            if let Err(e) = step {
                result = Err(if done == 0 {
                    e
                } else {
                    format!("{e}; the first {done} of {} parts were already typed, so don't type them again", runs.len())
                });
                break;
            }
        }
        let Some(saved) = saved else { return result.map(|()| false) };
        sleep(settle);
        let restored = self
            .console(&[format!("clipboard set-hex {saved}")])
            .map(drop)
            .map_err(|e| format!("the clipboard wasn't restored: {}", self.clipboard_error(e)));
        match (result, restored) {
            (Ok(()), Ok(())) => Ok(true),
            (Err(e), Ok(())) => Err(e),
            (Ok(()), Err(e)) => Err(format!("the text was typed, but {e}")),
            (Err(paste), Err(restore)) => Err(format!("{paste}; also, {restore}")),
        }
    }

    /// The guest clipboard as hex (`clipboard get-hex`: exact, where `clipboard get` loses
    /// newlines and spaces to the console's line format).
    fn clipboard_hex(&self) -> Result<String, String> {
        let lines = self.console(&["clipboard get-hex".into()]).map_err(|e| self.clipboard_error(e))?;
        Ok(lines.first().map_or("", |l| l.trim()).to_owned())
    }

    /// Waits for emu to report the queued clipboard text as taken by the guest.
    fn await_delivery(&self, wait: Duration) -> Result<(), String> {
        let deadline = Instant::now() + wait;
        loop {
            let lines = self.console(&["clipboard status".into()]).map_err(|e| self.clipboard_error(e))?;
            let status = lines.first().map_or("", |l| l.trim());
            if status == "delivered" {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let why = if status == "no-guest" {
                    "the guest's clipboard agent isn't connected (is the device still booting?)"
                } else {
                    "the guest hasn't taken it"
                };
                return Err(format!(
                    "the text to paste wasn't delivered to {} within {} ms: {why}; this part wasn't pasted",
                    self.info.name,
                    wait.as_millis()
                ));
            }
            sleep(CLIP_POLL);
        }
    }

    /// An emu from before `clipboard get-hex` answers with the old `clipboard` usage line.
    fn clipboard_error(&self, e: String) -> String {
        if e.contains("usage: clipboard") && !e.contains("set-hex") {
            format!("{}'s emu predates exact clipboard text (`clipboard set-hex`): boot it with this build's emu", self.info.name)
        } else {
            e
        }
    }

    fn type_keys(&self, android: &Android, text: &str) -> Result<(), String> {
        if self.keys_by_adb() {
            return self.input_by_adb(android, &sim_core::stock_keys::text(text)?);
        }
        let strokes = text
            .chars()
            .enumerate()
            .map(|(i, c)| keystroke(c).ok_or_else(|| sim_core::hid::no_key_message(i + 1)))
            .collect::<Result<Vec<_>, _>>()?;
        self.strokes(&strokes)
    }

    /// Presses each key stroke (HID usage, with shift if set), in one console session, paced
    /// ([`textedit::ANDROID_KEY_GAP`]).
    pub fn strokes(&self, strokes: &[KeyStroke]) -> Result<(), String> {
        let shift = linux_keycode(KEY_LEFT_SHIFT).unwrap_or(42);
        let mut commands = Vec::with_capacity(strokes.len());
        for stroke in strokes {
            let code = linux_keycode(stroke.usage).ok_or_else(|| format!("HID usage {:#x} has no Android key", stroke.usage))?;
            commands.push(if stroke.shift {
                format!("event send EV_KEY:{shift}:1 EV_KEY:{code}:1 EV_KEY:{code}:0 EV_KEY:{shift}:0")
            } else {
                format!("event send EV_KEY:{code}:1 EV_KEY:{code}:0")
            });
        }
        self.paced(&commands)
    }

    /// Simulated location.
    pub fn set_location(&self, latitude: f64, longitude: f64) -> Result<(), String> {
        sim_core::input_check::location(latitude, longitude)?;
        // The console takes longitude first.
        self.console(&[format!("geo fix {longitude} {latitude}")]).map(drop)
    }

    /// Takes the simulated location away: the receiver has no fix until the next one. simee's
    /// emulator only (the stock console can set a fix, not forget it).
    pub fn clear_location(&self) -> Result<(), String> {
        self.console(&["geo clear".to_owned()])
            .map(drop)
            .map_err(|e| format!("the location can't be cleared here (simee's own emulator can, from this version on): {e}"))
    }

    /// Rotates the device 90° clockwise (the virtual accelerometer) and reports what the guest
    /// did: its display's rotation once it turned, or after [`ROTATE_SETTLE`] without turning,
    /// with why it stayed (the app in front pins its orientation or keeps to one axis, auto-rotate
    /// is off, or the turn is upside down). It returns after one read when the guest can't turn
    /// ([`WindowState::wont_turn`](sim_core::window::WindowState::wont_turn)). Read with
    /// `dumpsys window displays` over adb (API 24-27, whose dump has no rotation, add `dumpsys
    /// input`'s `SurfaceOrientation:`): without adb, or when the guest's window manager
    /// doesn't answer, the rotate is sent and nothing is reported.
    pub fn rotate(&self, android: &Android) -> Result<Rotated, String> {
        self.rotate_within(android, ROTATE_SETTLE)
    }

    /// The guest's safe area as its window manager reports it (`dumpsys window displays`' insets
    /// state, [`sim_core::safe_area::android`]), within adb's query deadline. An error says why
    /// there's none (no adb, no answer, or a dump without the insets this reads).
    pub fn safe_area(&self, android: &Android) -> Result<sim_core::safe_area::SafeArea, String> {
        self.running()?;
        let adb = self.adb(android)?;
        let text = adb.shell("dumpsys window displays", adb.deadlines.query)?;
        sim_core::safe_area::android(&text).ok_or_else(|| "the guest's window manager reported no insets simee reads".to_owned())
    }

    fn rotate_within(&self, android: &Android, settle: Duration) -> Result<Rotated, String> {
        self.running()?;
        let adb = self.adb(android).ok();
        // One deadline covers every read, the one before the turn included: a wedged adbd can't
        // stretch a rotate past `settle`. Each read gets what is left (the one before the turn,
        // which delays the turn itself, at most ROTATE_BEFORE and a third of the wait).
        let deadline = crate::clock::now(crate::clock::Scope::Wait) + settle;
        // What is left of the wait; once nothing is, later deadlines on this thread run on the plain clock.
        let left = || {
            let left = deadline.saturating_duration_since(crate::clock::now(crate::clock::Scope::Wait));
            if left.is_zero() {
                crate::clock::expired();
            }
            left
        };
        let read = |adb: &apps::Adb, limit: Duration| adb.window_state(limit);
        let before = adb.as_ref().and_then(|adb| read(adb, ROTATE_BEFORE.min(settle / 3)));
        self.console(&["rotate".into()])?;
        let turned = crate::clock::now(crate::clock::Scope::Wait);
        let (Some(adb), Some(before)) = (adb, before) else { return Ok(Rotated::default()) };
        // The guest can't follow the turn when the app in front pins its orientation, or when
        // auto-rotate is off and the app doesn't ask for the sensor over it: its rotation is
        // known now, one more read confirms it. Any other state may still turn, later on a busy
        // guest (an app kept to landscape follows the sensor to its other side), so it is read
        // until it turns or the wait is over.
        let refused = before.wont_turn();
        let mut last = None;
        loop {
            let wait = left();
            if wait.is_zero() {
                break;
            }
            sleep(ROTATE_POLL.min(wait));
            let wait = left();
            if wait.is_zero() {
                break;
            }
            if let Some(now) = read(&adb, wait) {
                let done = refused || now.rotation != before.rotation;
                last = Some(now);
                if done {
                    break;
                }
            }
        }
        // No read after the turn answered in time: the guest's rotation is unknown.
        let Some(last) = last else { return Ok(Rotated::default()) };
        // emu shows a turn once the guest's rotation transition is over (#3056), a few hundred
        // ms after its window manager reports it: wait for that too, within the same deadline,
        // so a screenshot or tap right after this is in the new layout. Not under the stock
        // emulator, nor an emu that doesn't follow the guest's turn (`rotation: unknown`).
        let simee = self.running.as_ref().is_some_and(|r| r.simee);
        if let Some(turn) = last.rotation.filter(|r| simee && Some(*r) != before.rotation) {
            let behind = || {
                self.console(&["rotation".into()])
                    .is_ok_and(|lines| !lines.iter().any(|l| l.trim() == "rotation: unknown") && display_rotation(&lines) != turn)
            };
            while !left().is_zero() && behind() {
                sleep(ROTATE_POLL.min(left()));
            }
        }
        // What the guest had to turn in: from the turn, not from the read before it.
        let waited = deadline.saturating_duration_since(turned).as_secs_f64();
        Ok(Rotated { rotation: last.rotation, note: sim_core::window::stayed_note(&before, &last, waited) })
    }

    fn require(&self, input: InputMethod, what: &str) -> Result<(), String> {
        match self.info.kind() {
            Some(k) if k.accepts(input) => Ok(()),
            Some(k) => {
                // Name the device that has it (a foldable, a Wear OS watch), then what this one is (#4205).
                let needs = input.needs_form_factor().map_or_else(
                    || format!("a device with {}", input.label(Platform::Android)),
                    |f| format!("{} ({})", f.needed_device(Platform::Android), input.label(Platform::Android)),
                );
                Err(format!("{what} needs {needs}; {} is {}", self.info.name, k.label()))
            }
            None => Err(format!("{what}: {}'s form factor is unknown", self.info.name)),
        }
    }

    /// Sets a foldable's hinge angle (0 closed, 180 flat; a dual-screen turns on to 360, folded
    /// back). The emulator checks it against the AVD's hinge range. Foldables only. Under simee
    /// it returns once the new layout is on screen (`Device::fold_shown`).
    pub fn fold(&self, angle: f32) -> Result<(), String> {
        self.require(InputMethod::Hinge, "folding")?;
        check_hinge_angle(angle)?;
        let command = format!("sensor set hinge-angle0 {angle}");
        self.console(std::slice::from_ref(&command))?;
        self.fold_shown(&command, FOLD_SETTLE)
    }

    /// Moves a foldable's hinge to `posture` (the console's `posture <id>`, as stock's). Foldables
    /// only; the emulator refuses a posture the AVD's hinge doesn't have, and under simee the error
    /// names the ones it has. Under simee it returns once the new layout is on screen
    /// (`Device::fold_shown`).
    pub fn posture(&self, posture: sim_core::fold::StockPosture) -> Result<(), String> {
        self.require(InputMethod::Hinge, "folding")?;
        let command = format!("posture {}", posture.id());
        self.console(std::slice::from_ref(&command)).map_err(|e| self.posture_refused(posture, e))?;
        self.fold_shown(&command, FOLD_SETTLE)
    }

    /// The console's refusal `e` of `posture`, with the postures the hinge has instead of stock's
    /// number for it (#3056). Any other error, and one from an emulator that doesn't list them,
    /// stays as it is.
    fn posture_refused(&self, posture: sim_core::fold::StockPosture, e: String) -> String {
        if !e.contains("not supported") {
            return e;
        }
        match self.fold_state() {
            Ok(Some(s)) if !s.postures.is_empty() => {
                let has = s.postures.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ");
                format!("{} has no `{}` posture (it has {has})", self.info.name, posture.name())
            }
            _ => e,
        }
    }

    /// Folds a foldable to its folded screen (the console's `fold`: a fold-in shut, a dual-screen
    /// folded back), or unfolds it flat (`unfold`). Foldables only. Under simee it returns once
    /// the new layout is on screen (`Device::fold_shown`).
    pub fn fold_display(&self, folded: bool) -> Result<(), String> {
        self.require(InputMethod::Hinge, "folding")?;
        let command = if folded { "fold" } else { "unfold" }.to_owned();
        self.console(std::slice::from_ref(&command))?;
        self.fold_shown(&command, FOLD_SETTLE)
    }

    /// Waits, after `command` moved the hinge, until emu shows the guest's new layout (#3056):
    /// emu keeps showing the old one until the guest has laid out at the new size (its `wm size`
    /// goes over adb) and finished its display change, and its `fold status` says
    /// `view: waiting` meanwhile. So a screenshot or tap right after a fold is in the new
    /// layout, as after [`Device::rotate`]. Polled within `settle`; still waiting then is an
    /// error. At once under the stock emulator or an emu that doesn't say (no `view:` line).
    fn fold_shown(&self, command: &str, settle: Duration) -> Result<(), String> {
        if !self.running()?.simee {
            return Ok(());
        }
        let start = crate::clock::now(crate::clock::Scope::Wait);
        let deadline = start + settle;
        loop {
            let lines = self.console(&["fold status".into()])?;
            let Some(state) = sim_core::fold::FoldState::parse(&lines).filter(sim_core::fold::FoldState::waiting) else {
                return Ok(());
            };
            let now = crate::clock::now(crate::clock::Scope::Wait);
            if now >= deadline {
                crate::clock::expired();
                return Err(format!(
                    "`{command}` on {}: the emulator still showed the layout from before it {:.1} s later; the guest \
                     hasn't laid out at {}x{} (its `wm size` goes over adb: check `adb -s emulator-{} shell wm size`)",
                    self.info.name,
                    settle.as_secs_f64(),
                    state.width,
                    state.height,
                    self.running()?.console_port,
                ));
            }
            sleep(FOLD_POLL.min(deadline - now));
        }
    }

    /// A foldable's hinge as the emulator has it (simee's `fold status`); None from an emulator
    /// that doesn't say, the stock one among them (it isn't asked: it refuses the command).
    pub fn fold_state(&self) -> Result<Option<sim_core::fold::FoldState>, String> {
        self.require(InputMethod::Hinge, "folding")?;
        if !self.running()?.simee {
            return Ok(None);
        }
        Ok(sim_core::fold::FoldState::parse(&self.console(&["fold status".into()])?))
    }

    /// Turns the rotary input (Wear OS crown or bezel) by `ticks` clicks, which the emulator
    /// scales to stock's 15 units per click (`sim_core::stream::wheel_units`); positive turns forward,
    /// down a list. Watches only.
    pub fn rotary(&self, ticks: i32) -> Result<(), String> {
        self.require(InputMethod::Rotary, "rotary input")?;
        self.with_display(self.avd()?, |d| d.send(&Input::crown(ticks)))
    }

    /// An XR control (head pose, environment, input mode, pointer) through simee's `xr` console
    /// command; returns its reply lines. Android XR devices only.
    pub fn xr(&self, command: &XrCommand) -> Result<Vec<String>, String> {
        match self.info.kind() {
            Some(k) if k.sub_platform == SubPlatform::Android(AndroidOs::Xr) => self.console(&[command.console()]),
            Some(k) => Err(format!("XR controls need an Android XR device; {} is {}", self.info.name, k.label())),
            None => Err(format!("XR controls: {}'s form factor is unknown", self.info.name)),
        }
    }

    /// Sets a vehicle HAL property through the emulator's `car` console command (an simee
    /// extension). `property` is a VHAL name (`GEAR_SELECTION`, `gear`) or id; `value` is typed
    /// by the property (`drive`, `12.5`, `true`). Automotive devices only.
    pub fn vehicle_set(&self, property: &str, area_id: i32, value: &str) -> Result<(), String> {
        self.require(InputMethod::HeadUnit, "the vehicle HAL")?;
        // Checked here so a bad name or value fails before any emulator is involved.
        let prop = vhal::property(property)?;
        vhal::parse_value(prop, area_id, value)?;
        self.console(&[format!("car set {prop:#x} {area_id} {value}")]).map(drop)
    }

    /// A vehicle HAL property's current value, read from the guest. Automotive devices only.
    pub fn vehicle_get(&self, property: &str, area_id: i32) -> Result<vhal::Reading, String> {
        self.require(InputMethod::HeadUnit, "the vehicle HAL")?;
        let prop = vhal::property(property)?;
        let lines = self.console(&[format!("car get {prop:#x} {area_id}")])?;
        lines.iter().find_map(|l| vhal::Reading::parse(l)).ok_or_else(|| format!("unexpected `car get` reply: {lines:?}"))
    }

    /// Every vehicle HAL property's current value. Automotive devices only.
    pub fn vehicle_list(&self) -> Result<Vec<vhal::Reading>, String> {
        self.require(InputMethod::HeadUnit, "the vehicle HAL")?;
        Ok(self.console(&["car list".into()])?.iter().filter_map(|l| vhal::Reading::parse(l)).collect())
    }
}

/// How long one adb probe may take: a wedged adb server answers nothing, and the probe must not
/// hold the boot past its deadline.
const ADB_PROBE_LIMIT: Duration = Duration::from_secs(5);

/// Consecutive hard adb failures after which a simee-run device is judged by its console instead.
const ADB_HARD_FAILS: u32 = 3;

/// What the boot wait has seen of adb: only the latest probe's failure (an earlier one, from
/// before adb recovered, would mislead the timeout message) and how many hard ones in a row.
#[derive(Debug, Default)]
struct AdbSeen {
    failure: Option<String>,
    hard_fails: u32,
}

impl AdbSeen {
    /// Records one probe: `Some(line)` for an adb failure, `None` when adb answered.
    fn see(&mut self, failure: Option<String>, hard: bool) {
        self.hard_fails = if failure.is_some() && hard { self.hard_fails + 1 } else { 0 };
        self.failure = failure;
    }
}

/// What one look at a running instance found.
#[derive(Debug, PartialEq)]
enum Probe {
    Booted,
    /// adb answered and the guest isn't up yet.
    Waiting,
    /// adb was not asked (simee's console didn't answer, or the display judges the guest): the
    /// guest isn't known to be up, and what adb last said still stands.
    NotAsked,
    /// adb itself failed: its last stderr line (or why it couldn't run), and whether it's the kind
    /// of failure a booting guest never causes (a hang, a version mismatch, no server).
    AdbFailed {
        line: String,
        hard: bool,
    },
}

#[cfg(test)]
thread_local! {
    /// Tests: how long the look for an "isn't responding" dialog waits on adb on this thread, in
    /// place of [`ADB_PROBE_LIMIT`].
    static TEST_ANR_LIMIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// Tests: how often a boot on this thread looks again at an "isn't responding" dialog, in
    /// place of [`settle::BOOT_ANR_POLL`].
    static TEST_ANR_POLL: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// Tests: how often a boot on this thread asks adb while the log hasn't said the guest booted,
    /// in place of [`ADB_FALLBACK`].
    static TEST_ADB_FALLBACK: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// The process of the "isn't responding" dialog listed on the booted instance `r`, shown or about
/// to be ([`settle::ANR_DIALOG`]): `Some(None)` when none is, `None` when adb couldn't ask.
fn anr_dialog(r: &Running, adb: &Path) -> Option<Option<String>> {
    let mut cmd = Command::new(adb);
    cmd.args(["-s", &r.serial(), "shell", settle::ANR_DIALOG]);
    // Time-limited like every boot probe: a hung adb must not hold the boot past its deadline.
    #[cfg(test)]
    let limit = TEST_ANR_LIMIT.get().unwrap_or(ADB_PROBE_LIMIT);
    #[cfg(not(test))]
    let limit = ADB_PROBE_LIMIT;
    let out = run_limited(cmd, limit).ok()?;
    out.success.then(|| sim_core::window::anr_dialog(&out.stdout))
}

/// Whether a running instance has finished booting.
#[cfg(all(test, unix))]
fn booted(r: &Running, adb: Option<&Path>) -> bool {
    probe(r, adb, ADB_PROBE_LIMIT, true) == Probe::Booted
}

/// Looks at a running instance: `sys.boot_completed` through `adb` (one probe at most `limit`)
/// when given. Without adb (none found, or a broken one) the console stands in only once emu's own
/// `boot completed` line was read (`logged_boot`) and the console answers: the display's frame
/// count says nothing, the boot animation presents frames. An adb that fails says how.
fn probe(r: &Running, adb: Option<&Path>, limit: Duration, logged_boot: bool) -> Probe {
    probe_within(r, adb, limit, CONSOLE_GRACE, logged_boot)
}

/// [`probe`] with how long a simee console may stay silent before the guest counts as not asked.
fn probe_within(r: &Running, adb: Option<&Path>, limit: Duration, console_grace: Duration, logged_boot: bool) -> Probe {
    let started = Instant::now();
    // Only simee's console is pinged here; for the stock emulator (whose console also wants its
    // auth token first) adb alone says whether it has booted.
    let console_up = !r.simee
        || loop {
            if console::send(r.console_port, &["ping".into()]).is_ok() {
                break true;
            }
            if started.elapsed() > console_grace || !r.alive() {
                break false;
            }
            sleep(Duration::from_millis(200));
        };
    if !console_up {
        return Probe::NotAsked;
    }
    let up = |yes: bool, otherwise: Probe| if yes { Probe::Booted } else { otherwise };
    match adb {
        Some(adb) => {
            let mut cmd = Command::new(adb);
            cmd.args(["-s", &r.serial(), "shell", "getprop", "sys.boot_completed"]);
            match run_limited(cmd, limit) {
                Ok(out) if out.success => up(out.stdout.trim() == "1", Probe::Waiting),
                Ok(out) => {
                    let line = last_line(&out.stderr).unwrap_or_else(|| "adb failed without a message".into());
                    let hard = adb_error_is_hard(&line);
                    Probe::AdbFailed { line, hard }
                }
                Err(line) => Probe::AdbFailed { line, hard: true },
            }
        }
        // The console answered above (`ping`, an error on a timeout since #3962), and emu said
        // the guest booted: neither is true of a stalled console or a boot animation.
        None => up(logged_boot, Probe::NotAsked),
    }
}

/// The last non-empty line of `text`, trimmed.
fn last_line(text: &str) -> Option<String> {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned)
}

/// Whether an adb error line is one a healthy adb never prints while a guest boots. `device
/// offline`, `device '…' not found` and `unauthorized` come and go as adbd starts, so they are not.
fn adb_error_is_hard(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("doesn't match this client")
        || l.contains("cannot connect to daemon")
        || l.contains("timed out")
        || l.contains("protocol fault")
        || l.contains("could not install *smartsocket* listener")
}

/// What to do about adb's last error, for a boot that timed out.
fn adb_fix(line: &str) -> &'static str {
    let l = line.to_ascii_lowercase();
    if l.contains("doesn't match this client") {
        "an adb server of another version is running: `adb kill-server`, or use one adb for every tool"
    } else if l.contains("unauthorized") {
        "the device doesn't trust this host's adb key: accept it on the device, or check the adb keys (#2278)"
    } else if l.contains("offline") {
        "adbd isn't answering yet or is stuck: `adb kill-server`, then retry"
    } else if l.contains("timed out") || l.contains("cannot connect") || l.contains("smartsocket") {
        "the adb server is wedged or unreachable: `adb kill-server`; check that ANDROID_ADB_SERVER_PORT, if set, is the port the server listens on"
    } else {
        "run `adb devices` to see how adb sees the device; ANDROID_ADB_SERVER_PORT points adb at another server"
    }
}

/// The adb path, its version line and its last error, with the fix, for a boot's timeout message.
fn adb_report(adb: &Path, line: &str) -> String {
    let mut cmd = Command::new(adb);
    cmd.arg("version");
    let version =
        run_limited(cmd, Duration::from_secs(2)).ok().and_then(|o| last_line(&o.stdout)).unwrap_or_else(|| "version unknown".into());
    format!("; adb {} ({version}) last said `{line}`: {}", adb.display(), adb_fix(line))
}

/// A finished child: whether it succeeded, and what it printed.
struct Finished {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs `cmd` for at most `limit`, killing it after. `Err` is why it couldn't run or didn't finish.
fn run_limited(mut cmd: Command, limit: Duration) -> Result<Finished, String> {
    use std::io::Read;
    use std::sync::mpsc;
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    // Read on threads, and wait for them only briefly: a server the client started may keep the
    // pipes open after the client exits.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut p) = pipe {
                let mut bytes = Vec::new();
                let _ = p.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            let _ = tx.send(text);
        });
        rx
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let deadline = Instant::now() + limit;
    let pace = sim_core::child_wait::Pace::new(Duration::from_millis(10));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => pace.rest(),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out after {}s", limit.as_secs_f64()));
            }
            Err(e) => return Err(format!("waiting for {program}: {e}")),
        }
    };
    let grace = Duration::from_millis(500);
    Ok(Finished {
        success: status.success(),
        stdout: out.recv_timeout(grace).unwrap_or_default(),
        stderr: err.recv_timeout(grace).unwrap_or_default(),
    })
}

/// The camera links simee keeps for an AVD, in its state directory ([`emu_avd::state_dir`]): one
/// `back=<source id>` / `front=<source id>` line each (`sim-api`'s `camera_link` writes it). Every
/// boot from here passes them to emu as `-camera-back` / `-camera-front`, so they come back after
/// a reboot or a server restart.
pub const CAMERAS_FILE: &str = "cameras.ini";

/// The cameras emu has, in the order [`saved_cameras`] returns them.
pub const CAMERA_FACINGS: [&str; 2] = ["back", "front"];

/// The saved camera links of the AVD in `avd_dir` ([`CAMERAS_FILE`]): (facing, source id), back
/// first. A missing file is no links; a line that isn't a valid link is skipped (see
/// [`saved_cameras_warnings`]).
pub fn saved_cameras(avd_dir: &Path) -> Vec<(String, String)> {
    read_cameras(avd_dir).0
}

/// A warning for each line of the AVD's [`CAMERAS_FILE`] that [`saved_cameras`] skips, naming
/// the file and the line. A boot prints them and goes on with the valid links.
pub fn saved_cameras_warnings(avd_dir: &Path) -> Vec<String> {
    read_cameras(avd_dir).1
}

/// What a boot passes emu for a saved link: the link itself, except another device's screen
/// (`device:`), which emu never captures: the simee server does, and serves it to this camera on
/// [`camera_feed_socket`], which emu reads as `feed:<socket>` (the test card stands in until the
/// server serves it).
fn camera_arg(avd_dir: &Path, facing: &str, source: &str) -> String {
    match source.split_once(':') {
        Some((kind, _)) if kind.eq_ignore_ascii_case("device") => format!("feed:{}", camera_feed_socket(avd_dir, facing).display()),
        _ => source.to_owned(),
    }
}

/// The longest path a Unix socket takes (`sun_path` is 104 bytes on macOS, NUL included).
const MAX_SOCKET_PATH: usize = 103;

/// The socket the simee server serves camera `facing` of the AVD in `avd_dir` on when it is linked
/// to another device's screen: `cam-<facing>.sock` in the AVD's state directory, or, when that is
/// too long for a Unix socket, `<hash of the state directory>-cam-<facing>.sock` in
/// `/tmp/simee-<uid>` (named by the user id, never `$USER` or `$TMPDIR`, so a boot run with another
/// environment than the server's agrees with it; short enough for any AVD home). The same path as
/// `sim_camera::feed::socket_path_in` gives (which also makes that directory private): the server
/// serves it, the boot hands it to emu.
pub fn camera_feed_socket(avd_dir: &Path, facing: &str) -> PathBuf {
    let dir = emu_avd::state_dir(avd_dir);
    let name = format!("cam-{facing}.sock");
    let path = dir.join(&name);
    if path.as_os_str().len() <= MAX_SOCKET_PATH {
        return path;
    }
    let hash = dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    // No user id (no writable /tmp): a directory nothing serves, so the camera shows the test card;
    // the server can't serve there either, and its link says why.
    let uid = own_uid().map_or_else(|| "unknown".to_owned(), |u| u.to_string());
    Path::new("/tmp").join(format!("simee-{uid}")).join(format!("{hash:016x}-{name}"))
}

/// This process's user id, read once off a file it creates (exclusively) in `/tmp`, as
/// `sim_camera::feed` does: no `libc` call (unsafe) and no environment variable.
#[cfg(unix)]
fn own_uid() -> Option<u32> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    static UID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let probe = Path::new("/tmp").join(format!(".simee-uid-{}-{nanos}", std::process::id()));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&probe).ok()?;
        let uid = file.metadata().map(|m| m.uid()).ok();
        drop(file);
        let _ = std::fs::remove_file(&probe);
        uid
    })
}

#[cfg(not(unix))]
fn own_uid() -> Option<u32> {
    None
}

/// Whether `v` is a camera source emu takes (`-camera-back`): none, a stock value, `webcamN`, or
/// `<kind>:<rest>` of a simee source kind (`device:` is passed as its feed, [`camera_arg`]). emu
/// checks the rest (a color, a path) itself.
fn camera_source_ok(v: &str) -> bool {
    if matches!(v, "none" | "emulated" | "virtualscene") {
        return true;
    }
    if v.strip_prefix("webcam").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return true;
    }
    v.split_once(':').is_some_and(|(kind, rest)| {
        ["webcam", "pattern", "qr", "text", "image", "video", "solid", "device"].contains(&kind) && !rest.trim().is_empty()
    })
}

fn read_cameras(avd_dir: &Path) -> (Vec<(String, String)>, Vec<String>) {
    let path = emu_avd::state_dir(avd_dir).join(CAMERAS_FILE);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (mut links, mut warnings) = (Vec::new(), Vec::new());
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let skip = |why: &str| format!("{}: line {}: {why} ({line:?}); skipped", path.display(), n + 1);
        match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            None => warnings.push(skip("not `back=<source>` or `front=<source>`")),
            Some((k, _)) if !CAMERA_FACINGS.contains(&k) => warnings.push(skip("a camera is back or front")),
            Some((_, v)) if !camera_source_ok(v) => warnings.push(skip("not a camera source")),
            Some((k, v)) => links.push((k.to_owned(), v.to_owned())),
        }
    }
    links.sort_by_key(|(k, _)| CAMERA_FACINGS.iter().position(|f| f == k));
    links.dedup_by(|a, b| a.0 == b.0);
    (links, warnings)
}

/// Holds the lock of one of simee's files in a state directory (an `flock` on `<file>.lock`) until
/// dropped, so two saves of it run one after the other. The operating system releases it when the
/// holder dies, so there is no staleness clock: a holder may run as long as it needs (a Wear
/// pairing holds its members' locks across a phone reboot) and nobody takes its lock over. The
/// file stays in place after the release: removing it would let a waiter lock the old file while a
/// newcomer creates a new one. Camera links (`cameras.ini`) and device links (`links.json`, on both
/// platforms) take it. An older simee beside this one still treats the file as a lock that goes
/// stale after 30 s, so a mixed pair can race until both are upgraded.
pub struct StateLock(std::fs::File);

impl StateLock {
    /// Takes `dir`'s lock for `file`, creating `dir`; waits up to 10 s for another holder.
    pub fn take(dir: &Path, file: &str) -> Result<StateLock, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!("{file}.lock"));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(StateLock(f)),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() <= deadline => sleep(Duration::from_millis(2)),
                Err(std::fs::TryLockError::WouldBlock) => return Err(format!("{}: another save holds the lock", path.display())),
                Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        // Let go now, not when the last copy of the descriptor closes: a child forked by another
        // thread and not yet exec'ed holds one.
        let _ = self.0.unlock();
    }
}

/// Writes `text` to `dir/file` through a temporary file of this call's own, renamed into place, so
/// a reader never sees half of it (`None`: removes the file). Take the file's [`StateLock`] first.
pub fn write_state_file(dir: &Path, file: &str, text: Option<&str>) -> Result<(), String> {
    let path = dir.join(file);
    let Some(text) = text else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        };
    };
    static SAVES: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!("{file}.{}.{}.tmp", std::process::id(), SAVES.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Replaces the saved camera links of the AVD in `avd_dir` (none: removes the file). Written to a
/// temporary file of its own and renamed, under the AVD's lock, so a boot never reads half a file
/// and concurrent saves don't collide.
pub fn save_cameras(avd_dir: &Path, links: &[(String, String)]) -> Result<(), String> {
    let dir = emu_avd::state_dir(avd_dir);
    let _lock = StateLock::take(&dir, CAMERAS_FILE)?;
    write_cameras(&dir, links)
}

/// Reads the saved links, applies `change` and saves them, all under the AVD's lock: concurrent
/// updates each see the other's, so none is lost. Returns what was saved.
pub fn update_cameras(avd_dir: &Path, change: impl FnOnce(&mut Vec<(String, String)>)) -> Result<Vec<(String, String)>, String> {
    let dir = emu_avd::state_dir(avd_dir);
    let _lock = StateLock::take(&dir, CAMERAS_FILE)?;
    let mut links = saved_cameras(avd_dir);
    change(&mut links);
    links.sort_by_key(|(f, _)| CAMERA_FACINGS.iter().position(|c| c == f));
    write_cameras(&dir, &links)?;
    Ok(links)
}

fn write_cameras(dir: &Path, links: &[(String, String)]) -> Result<(), String> {
    if links.is_empty() {
        return write_state_file(dir, CAMERAS_FILE, None);
    }
    let mut text = String::new();
    for (facing, source) in links {
        if !CAMERA_FACINGS.contains(&facing.as_str()) || source.contains(['\n', '\r']) || source.trim().is_empty() {
            return Err(format!("can't save camera link {facing}={source:?}: a camera is back or front, its source one line"));
        }
        text.push_str(&format!("{facing}={}\n", source.trim()));
    }
    write_state_file(dir, CAMERAS_FILE, Some(&text))
}

/// The last `n` lines of a device's guest console (`<avd>/simee/console.log`). Without
/// `-show-kernel` (or `EMU_CONSOLE=full`) emu keeps the console quiet: only critical kernel
/// messages and panics, so for a normal boot it's empty.
pub fn console_log_tail(avd_dir: &Path, n: usize) -> Vec<String> {
    file_tail(&emu_avd::state_dir(avd_dir).join("console.log"), n)
}

/// Where [`Device::boot`] has emu write the guest's logcat, in the AVD's state directory
/// ([`emu_avd::state_dir`]; `-logcat-output`; it rolls over to `logcat.txt.1` at 4 MiB). Filter
/// [`LOGCAT_FILTER`].
pub const LOGCAT_FILE: &str = "logcat.txt";

/// The logcat filter devices booted here stream to [`LOGCAT_FILE`]: info and up. hvc1 takes
/// whole buffers per kick, so it costs the guest logcat's formatting, not vCPU exits per byte.
pub const LOGCAT_FILTER: &str = "*:I";

/// The last `n` lines of a device's logcat stream ([`LOGCAT_FILE`], the rolled-over file
/// before it when the current one is short).
pub fn logcat_tail(avd_dir: &Path, n: usize) -> Vec<String> {
    let dir = emu_avd::state_dir(avd_dir);
    let current = file_tail(&dir.join(LOGCAT_FILE), n);
    if current.len() >= n {
        return current;
    }
    let mut older = file_tail(&dir.join(format!("{LOGCAT_FILE}.1")), n - current.len());
    older.extend(current);
    older
}

/// What a device panel shows, newest last, at most `n` lines: the console's critical lines (a
/// panic, init's FATAL; at most a quarter of `n`) then logcat's.
pub fn device_log_tail(avd_dir: &Path, n: usize) -> Vec<String> {
    let mut lines = console_log_tail(avd_dir, n / 4);
    let rest = n - lines.len();
    lines.extend(logcat_tail(avd_dir, rest));
    lines
}

/// The last `n` lines of `path`. Reads from the end, 64 KiB at a time, until it has them: logs
/// grow to megabytes, and the desktop asks every two seconds. Bytes that aren't UTF-8 show as
/// U+FFFD.
fn file_tail(path: &Path, n: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    const STEP: u64 = 64 * 1024;
    if n == 0 {
        return Vec::new();
    }
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return Vec::new() };
    let mut window = STEP.min(len);
    let tail = loop {
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(len - window)).and_then(|_| f.by_ref().take(window).read_to_end(&mut buf)).is_err() {
            return Vec::new();
        }
        // More newlines than lines wanted: even after dropping the partial first line, enough.
        if window == len || buf.iter().filter(|&&b| b == b'\n').count() > n {
            if window < len {
                let first = buf.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
                buf.drain(..first);
            }
            break buf;
        }
        window = (window * 2).min(len);
    };
    let text = String::from_utf8_lossy(&tail);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|l| (*l).to_owned()).collect()
}

/// How far a display is turned whose emulator's console answered `rotation` with `lines`
/// (`rotation: 90`); upright when the reply has no such line (an emu that predates it) or says
/// `rotation: unknown` (an image whose rotation emu doesn't read, API 29 and 30: its frames and
/// touches stay in panel space, as they are upright).
fn display_rotation(lines: &[String]) -> Rotation {
    lines.iter().find_map(|l| Rotation::from_degrees(l.strip_prefix("rotation: ")?.trim().parse().ok()?)).unwrap_or_default()
}

/// emu's frame count over one console session ([`Device::frame_counter`]).
pub struct FrameCounter(console::Session);

impl FrameCounter {
    /// The frames the guest has posted so far.
    pub fn read(&mut self) -> Result<u64, String> {
        let lines = self.0.command("frames")?;
        let line = lines.first().ok_or("emu's `frames` answered nothing")?;
        line.trim().parse().map_err(|_| format!("emu's `frames` answered {line:?}, not a count"))
    }
}

/// These run against `testing`'s fake emulator (a Unix socket per device, `/bin/sh` scripts for
/// adb), which Windows can't host until it has a transport.
/// The whole milliseconds a frame lasts at `hz`, rounded down so that no frame goes without a move, and 17 ms up to 60 Hz.
fn touch_step(hz: u32) -> Duration {
    Duration::from_millis(if hz > 60 { u64::from(1000 / hz) } else { 17 })
}

#[cfg(all(test, unix))]
mod tests {
    /// #3261: a holder past the old 30 s staleness mark keeps its lock, and its release leaves the
    /// next holder's alone.
    #[test]
    fn a_stop_waits_for_the_disks_and_not_for_a_stuck_emulator() {
        let (tick, looks) = (Duration::from_millis(5), std::cell::Cell::new(0));
        let looked = |n: i32| {
            looks.set(looks.get() + 1);
            looks.get() <= n
        };
        let limit = Duration::from_millis(20);
        // 30 looks of 5 ms are far over the limit; it writes all that time, then goes.
        assert_eq!(wait_stopped(limit, Duration::from_secs(60), tick, || looked(30), || true), Ok(()));
        assert_eq!(wait_stopped(limit, Duration::from_secs(60), tick, || true, || false), Err(""));
        let e = wait_stopped(limit, limit, tick, || true, || true).expect_err("the disk hangs");
        assert!(e.contains("writing its disks out"), "{e}");
    }

    #[test]
    fn a_swipe_moves_once_a_frame_of_a_fast_display() {
        let ms = |hz| touch_step(hz).as_millis();
        assert_eq!((ms(30), ms(60)), (17, 17), "as before");
        assert_eq!((ms(90), ms(120), ms(240)), (11, 8, 4));
    }

    #[test]
    fn state_lock_is_held_for_as_long_as_its_holder_lives() {
        let dir = std::env::temp_dir().join(format!("sa-statelock-{}", std::process::id()));
        let a = StateLock::take(&dir, "x.json").expect("a takes it");
        // Age the file past the old staleness mark: a live holder's lock is not a dead one's.
        let old = std::time::SystemTime::now() - Duration::from_secs(120);
        std::fs::File::options().write(true).open(dir.join("x.json.lock")).and_then(|f| f.set_modified(old)).expect("age");
        let held = std::thread::scope(|s| s.spawn(|| try_take_within(&dir, "x.json", Duration::from_millis(50))).join().expect("thread"));
        assert!(!held, "b took a's lock because its file was old");
        drop(a);
        let b = StateLock::take(&dir, "x.json").expect("b takes it after a");
        // `a`'s release was before `b`'s take, so nothing of it can reach `b`; and a third taker waits.
        assert!(!try_take_within(&dir, "x.json", Duration::from_millis(50)), "c got in beside b");
        drop(b);
        assert!(try_take_within(&dir, "x.json", Duration::from_millis(50)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A lock file a dead holder left behind (it is only a file now) is taken at once, and racing
    /// takers of it never overlap.
    #[test]
    fn state_lock_survives_a_dead_holders_file_and_racing_takers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("sa-statelock-race-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("y.json.lock"), b"").expect("file");
        let (inside, overlaps) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..20 {
                        let _lock = StateLock::take(&dir, "y.json").expect("take");
                        if inside.fetch_add(1, Ordering::SeqCst) != 0 {
                            overlaps.fetch_add(1, Ordering::SeqCst);
                        }
                        std::thread::yield_now();
                        inside.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(overlaps.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn try_take_within(dir: &Path, file: &str, wait: Duration) -> bool {
        let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join(format!("{file}.lock"))).expect("open");
        let deadline = Instant::now() + wait;
        loop {
            if f.try_lock().is_ok() {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn emu_candidates_follow_the_resolvers_order() {
        use sim_core::exe::Os;
        let t = Path::new("/src/target");
        let paths = |exe: &str| emu_candidates(Os::Unix, Some(Path::new(exe)), t).into_iter().map(|(_, p)| p).collect::<Vec<_>>();
        let (rel, dbg) = (PathBuf::from("/src/target/release/emu"), PathBuf::from("/src/target/debug/emu"));
        assert_eq!(paths("/opt/bin/simee"), [PathBuf::from("/opt/bin/emu"), rel.clone(), dbg.clone()]);
        assert_eq!(paths("/x/target/debug/simee"), [rel.clone(), PathBuf::from("/x/target/debug/emu"), dbg.clone()]);
        let app = "/opt/homebrew/Cellar/simee/0.7.0/simee.app/Contents/MacOS/simee-desktop";
        let packaged = PathBuf::from("/opt/homebrew/Cellar/simee/0.7.0/libexec/emu");
        assert_eq!(paths(app), [Path::new(app).with_file_name("emu"), packaged, rel.clone(), dbg.clone()]);
        // Whichever the resolver picks when only one file exists is that candidate.
        for exe in ["/opt/bin/simee", "/x/target/debug/simee", app] {
            for have in paths(exe) {
                let pick = choose_emu_for(Os::Unix, None, Some(Path::new(exe)), t, |p| p == have);
                assert_eq!(pick, have);
            }
        }
    }

    /// #6027: a release unpacked in a versioned directory and linked from a `bin/`.
    #[cfg(unix)]
    #[test]
    fn the_emu_beside_what_simee_links_to_is_found_after_the_one_beside_the_link() {
        use sim_core::exe::Os;
        let root = std::env::temp_dir().join(format!("sa-linked-emu-{}", std::process::id()));
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        let root = root.canonicalize().expect("real");
        let link = |to: &str| {
            let (dir, link) = (root.join(to), root.join("bin/simee"));
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join("simee"), "").expect("simee");
            std::fs::write(dir.join("emu"), "").expect("emu");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(dir.join("simee"), &link).expect("link");
            link
        };
        let target = root.join("target");
        let exe = link("simee-v0.7.0");
        let pick = |exe: &Path| choose_emu(None, Some(exe), &target, Path::is_file);
        assert_eq!(pick(&exe), root.join("simee-v0.7.0/emu"));
        let looked = emu_candidates(Os::HOST, Some(&exe), &target);
        assert_eq!(looked[0], ("beside this executable".to_owned(), root.join("bin/emu")));
        assert_eq!(looked[1], ("beside the file this executable links to".to_owned(), root.join("simee-v0.7.0/emu")));
        std::fs::write(root.join("bin/emu"), "").expect("emu");
        assert_eq!(pick(&exe), root.join("bin/emu"), "the path as invoked is first");
        std::fs::remove_file(root.join("bin/emu")).expect("remove");
        // A link to a debug build: the checkout's release `emu` still comes first.
        let exe = link("target/debug");
        assert_eq!(pick(&exe), root.join("target/debug/emu"));
        std::fs::create_dir_all(target.join("release")).expect("dir");
        std::fs::write(target.join("release/emu"), "").expect("emu");
        assert_eq!(pick(&exe), target.join("release/emu"));
        std::fs::remove_dir_all(root).expect("remove");
    }

    /// #5953: Homebrew's `bin/emu` is a script that starts the signed program.
    #[cfg(unix)]
    #[test]
    fn doctor_reads_the_program_behind_homebrews_script() {
        let dir = std::env::temp_dir().join(format!("sa-behind-script-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("make the folder");
        let (script, program) = (dir.join("emu"), dir.join("libexec-emu"));
        std::fs::write(&script, format!("#!/bin/bash\nexec \"{}\" \"$@\"\n", program.display())).expect("write the script");
        assert_eq!(behind_script(script.clone()), script, "nothing there to start");
        std::fs::write(&program, [0xcf, 0xfa, 0xed, 0xfe]).expect("write the program");
        assert_eq!(behind_script(script), program);
        assert_eq!(behind_script(program.clone()), program, "a program is itself");
        std::fs::remove_dir_all(dir).expect("remove the folder");
    }

    /// #1141: which hosts can boot which guests, and the old-API floor.
    #[test]
    fn a_blocked_image_comes_with_the_provision_that_fixes_it() {
        let x86_on_mac = create_blocker("macos", "aarch64", "system-images;android-36;google_apis;x86_64").expect("blocked");
        assert!(
            x86_on_mac.contains("x86_64 images") && x86_on_mac.contains("emu -provision 36 -tag google_apis -abi arm64-v8a"),
            "{x86_on_mac}"
        );
        let arm_on_linux = create_blocker("linux", "x86_64", "system-images;android-34;google_apis_playstore;arm64-v8a").expect("blocked");
        assert!(arm_on_linux.contains("-provision 34 -tag google_apis_playstore -abi x86_64"), "{arm_on_linux}");
        // A minor release and an extension level are packages of their own (#5199).
        for api in ["36.1", "37.0", "34-ext9"] {
            let why = create_blocker("macos", "aarch64", &format!("system-images;android-{api};default;x86_64")).expect("blocked");
            assert!(why.contains(&format!("emu -provision {api} -tag default -abi arm64-v8a")), "{why}");
        }
        assert_eq!(create_blocker("macos", "aarch64", "system-images;android-36;google_apis;arm64-v8a"), None);
        assert_eq!(create_blocker("linux", "x86_64", "system-images;android-36;google_apis;x86_64"), None);
        assert_eq!(create_blocker("macos", "aarch64", "not an image"), None);
        // API 28 has no fix to fetch.
        assert!(!create_blocker("macos", "aarch64", "system-images;android-28;google_apis;arm64-v8a").expect("old").contains("-provision"));
    }

    #[test]
    fn boot_blocker_follows_host_guest_and_api() {
        assert_eq!(boot_blocker("macos", "aarch64", false, Some(36)), None);
        assert_eq!(boot_blocker("linux", "aarch64", false, None), None);
        assert_eq!(boot_blocker("linux", "x86_64", true, Some(34)), None);
        assert!(boot_blocker("linux", "x86_64", false, Some(36)).expect("arm64 on x86").contains("arm64 images"));
        assert!(boot_blocker("macos", "aarch64", true, Some(36)).expect("x86 on mac").contains("x86_64 images"));
        assert!(boot_blocker("windows", "x86_64", false, None).is_some());
        assert!(boot_blocker("macos", "aarch64", false, Some(28)).expect("old").contains("API 28"));
        assert_eq!(boot_blocker("macos", "aarch64", false, Some(29)), None);
    }

    #[test]
    fn boot_blocker_with_fix_honors_allow_old() {
        let old = |allow| boot_blocker_with_fix("macos", "aarch64", false, Some(28), None, allow);
        assert!(old(false).expect("old").contains("API 28"));
        assert_eq!(old(true), None);
        // A wrong-architecture image stays blocked, and still names the fix at its own level.
        let x86 = boot_blocker_with_fix("macos", "aarch64", true, Some(34), Some(("34", "google_apis")), true).expect("x86 on mac");
        assert!(x86.contains("-provision 34 -tag google_apis -abi arm64-v8a"), "{x86}");
    }

    use super::*;
    use crate::testing::{fake_emulator, fake_stock_emulator, wait_for};

    #[test]
    fn device_types_are_the_hardware_new_avds_follow() {
        let types = device_types();
        let ids: Vec<&str> = types.iter().map(|t| t.identifier.as_str()).collect();
        assert_eq!(
            ids,
            [
                "phone",
                "tablet",
                "pixel_fold",
                "surface_duo",
                "wearos_large_round",
                "tv_1080p",
                "automotive_1024p_landscape",
                "xr_headset_device",
                "ai_glasses_device"
            ]
        );
        // Every supported Android form factor has one, and every one is Android's.
        for (f, p, kind) in sim_core::form_factor::matrix() {
            if p == Platform::Android && kind.is_ok() {
                assert!(types.iter().any(|t| t.form_factor == Some(f)), "{f:?}");
            }
        }
        assert!(types.iter().all(|t| t.platform == Platform::Android));
        let fold = &types[2];
        assert_eq!((fold.name.as_str(), fold.model.as_str(), fold.product_family.as_str()), ("Pixel Fold", "pixel_fold", "Android"));
        assert_eq!((fold.screen_width, fold.screen_height, fold.screen_scale), (2208.0, 1840.0, 2.625));
        let phone = &types[0];
        assert_eq!((phone.screen_width, phone.screen_height, phone.screen_scale), (720.0, 1280.0, 2.0));
        assert_eq!((types[4].product_family.as_str(), types[5].product_family.as_str()), ("Wear OS", "Android TV"));
        let glasses = types.last().expect("glasses");
        assert_eq!((glasses.screen_width, glasses.screen_height, glasses.screen_scale), (450.0, 450.0, 1.0));
        // A foldable's identifier is what `create` takes as `device`.
        for t in types.iter().filter(|t| t.form_factor == Some(FormFactor::Foldable)) {
            assert_eq!(sim_core::fold::device(&t.identifier).map(|d| d.id), Some(t.identifier.as_str()));
        }
    }

    struct Fixture {
        root: PathBuf,
        android: Android,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    /// An SDK with a mobile and a Wear OS image, and an empty AVD home.
    fn fixture(tag: &str) -> Fixture {
        // Under /tmp, not $TMPDIR: the fake display socket's path must fit a unix socket address
        // (104 bytes on macOS), and macOS's $TMPDIR alone takes about 50.
        let root = PathBuf::from("/tmp").join(format!("sa-{tag}-{}", std::process::id()));
        let sdk = root.join("sdk");
        for (dir, api, image_tag) in [
            ("android-36/google_apis/arm64-v8a", 36, "google_apis"),
            ("android-34/android-wear/arm64-v8a", 34, "android-wear"),
            ("android-33/google_apis/arm64-v8a", 33, "google_apis"),
        ] {
            let d = sdk.join("system-images").join(dir);
            std::fs::create_dir_all(&d).expect("image dir");
            std::fs::write(d.join("system.img"), b"s").expect("system.img");
            std::fs::write(
                d.join("source.properties"),
                format!("AndroidVersion.ApiLevel={api}\nPkg.Revision=7\nSystemImage.TagId={image_tag}\n"),
            )
            .expect("props");
        }
        let mut android = Android::new(Env { sdk_root: Some(sdk), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        Fixture { root, android }
    }

    #[test]
    fn emu_choice_prefers_release_and_an_explicit_override() {
        let target = Path::new("/repo/target");
        let exists = |files: &'static [&'static str]| move |p: &Path| files.iter().any(|f| Path::new(f) == p);
        let choose = |explicit: Option<&str>, exe: &str, files: &'static [&'static str]| {
            choose_emu(explicit.map(PathBuf::from), Some(Path::new(exe)), target, exists(files))
        };
        // An explicit path wins, even when it doesn't exist.
        assert_eq!(choose(Some("/x/emu"), "/repo/target/debug/simee", &["/repo/target/release/emu"]), PathBuf::from("/x/emu"));
        // A debug simee beside a debug emu starts the release one.
        let both = &["/repo/target/debug/emu", "/repo/target/release/emu"];
        assert_eq!(choose(None, "/repo/target/debug/simee", both), PathBuf::from("/repo/target/release/emu"));
        assert_eq!(choose(None, "/repo/target/debug/deps/e2e-1a2b", both), PathBuf::from("/repo/target/release/emu"));
        // Only a debug one exists: it's used rather than nothing.
        assert_eq!(choose(None, "/repo/target/debug/simee", &["/repo/target/debug/emu"]), PathBuf::from("/repo/target/debug/emu"));
        // A release simee, or an installed one, uses the emu beside it.
        assert_eq!(choose(None, "/repo/target/release/simee", both), PathBuf::from("/repo/target/release/emu"));
        assert_eq!(
            choose(None, "/opt/simee/bin/simee", &["/opt/simee/bin/emu", "/repo/target/release/emu"]),
            PathBuf::from("/opt/simee/bin/emu")
        );
        // Nothing found: the PATH.
        assert_eq!(choose(None, "/opt/simee/bin/simee", &[]), PathBuf::from("emu"));
    }

    #[test]
    fn windows_looks_for_emu_exe() {
        use sim_core::exe::Os;
        let target = Path::new("/repo/target");
        let has = |files: &'static [&'static str]| move |p: &Path| files.iter().any(|f| Path::new(f) == p);
        let win = |exe: &str, files: &'static [&'static str]| choose_emu_for(Os::Windows, None, Some(Path::new(exe)), target, has(files));
        // Beside an installed simee.exe.
        assert_eq!(
            win("/opt/simee/bin/simee.exe", &["/opt/simee/bin/emu.exe", "/opt/simee/bin/emu"]),
            PathBuf::from("/opt/simee/bin/emu.exe")
        );
        // A bare `emu` beside it isn't a Windows program.
        assert_eq!(win("/opt/simee/bin/simee.exe", &["/opt/simee/bin/emu"]), PathBuf::from("emu"));
        // The checkout's builds, release first.
        let both = &["/repo/target/debug/emu.exe", "/repo/target/release/emu.exe"];
        assert_eq!(win("/repo/target/debug/simee.exe", both), PathBuf::from("/repo/target/release/emu.exe"));
        assert_eq!(win("/repo/target/debug/simee.exe", &["/repo/target/debug/emu.exe"]), PathBuf::from("/repo/target/debug/emu.exe"));
        // Unix naming is unchanged.
        let unix = choose_emu_for(Os::Unix, None, Some(Path::new("/opt/simee/bin/simee")), target, has(&["/opt/simee/bin/emu"]));
        assert_eq!(unix, PathBuf::from("/opt/simee/bin/emu"));
        // Staged as `emulator/emu.exe`.
        assert_eq!(emulator_path(Path::new("/opt/simee/bin/emu.exe")), Some(PathBuf::from("/opt/simee/bin/emulator/emu.exe")));
    }

    #[test]
    fn emu_runs_from_a_path_containing_emulator() {
        assert_eq!(emulator_path(Path::new("/repo/target/release/emu")), Some(PathBuf::from("/repo/target/release/emulator/emu")));
        assert_eq!(emulator_path(Path::new("/opt/simee/bin/emu")), Some(PathBuf::from("/opt/simee/bin/emulator/emu")));
        // Already there: the SDK overlay's, or a staged one.
        assert_eq!(emulator_path(Path::new("/home/me/.simee/sdk/emulator/emulator")), None);
        assert_eq!(emulator_path(Path::new("/repo/target/release/emulator/emu")), None);
        // A bare name from the PATH has no directory to stage in.
        assert_eq!(emulator_path(Path::new("emu")), None);
    }

    #[test]
    fn windows_launch_names_and_lookup() {
        use sim_core::exe::Os;
        let present = |want: &'static [&'static str]| move |p: &Path| want.iter().any(|w| p == Path::new(w));
        let current = |want: &'static [&'static str]| move |p: &Path, _: &Path| want.iter().any(|w| p == Path::new(w));
        // The shipped emulator/emu.exe wins; without it, or when stale, emu.exe as is.
        let bin = Path::new("C:/simee/bin/emu.exe");
        assert_eq!(
            launch_target(bin, Os::Windows, current(&["C:/simee/bin/emulator/emu.exe"])),
            PathBuf::from("C:/simee/bin/emulator/emu.exe")
        );
        assert_eq!(launch_target(bin, Os::Windows, |_, _| false), bin);
        // A bare `emu` has no staged path: it runs as found.
        assert_eq!(launch_target(Path::new("emu"), Os::Windows, |_, _| true), PathBuf::from("emu"));
        assert_eq!(
            launch_target(Path::new("/x/emu"), Os::Windows, current(&["/x/emulator/emu.exe"])),
            PathBuf::from("/x/emulator/emu.exe")
        );
        // Bare lookup is emu.exe only: an emu.cmd on the PATH is not found.
        let path = "C:/a;C:/b";
        assert_eq!(resolve_bare_emu(Path::new("emu"), Os::Windows, path, present(&["C:/a/emu.cmd"])), None);
        assert_eq!(resolve_bare_emu(Path::new("emu"), Os::Windows, path, present(&["C:/b/emu.exe"])), Some(PathBuf::from("C:/b/emu.exe")));
        assert_eq!(resolve_bare_emu(Path::new("emu"), Os::Unix, "/a:/b", present(&["/b/emu"])), Some(PathBuf::from("/b/emu")));
    }

    #[test]
    fn staging_temp_names_are_unique_per_call() {
        let dir = Path::new("/x/emulator");
        assert_ne!(unique_tmp(dir), unique_tmp(dir));
    }

    #[test]
    fn a_stale_staged_copy_is_not_what_runs() {
        let root = std::env::temp_dir().join(format!("sa-stale-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("root");
        let bin = root.join("emu.exe");
        std::fs::write(&bin, b"one").expect("emu");
        let staged = stage_emulator_copy(&bin).expect("staged");
        let (have, want) = (std::fs::metadata(&staged).expect("m"), std::fs::metadata(&bin).expect("m"));
        assert!(copy_is_current(&have, &want));
        std::fs::write(&bin, b"rebuilt").expect("rebuilt");
        let want = std::fs::metadata(&bin).expect("m");
        assert!(!copy_is_current(&have, &want));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_relinked_emu_leaves_the_old_link_stale() {
        let root = std::env::temp_dir().join(format!("sa-relink-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("root");
        let bin = root.join("emu");
        std::fs::write(&bin, b"one").expect("emu");
        let staged = stage_emulator_path(&bin).expect("staged");
        let canon = std::fs::canonicalize(&bin).expect("canon");
        assert!(staged_is_current(&staged, &canon));
        assert_eq!(launch_target(&canon, sim_core::exe::Os::Unix, staged_is_current), staged);
        // cargo replaces the file: a new inode, the link still points at the old one.
        std::fs::remove_file(&bin).expect("rm");
        std::fs::write(&bin, b"two").expect("rebuilt");
        assert!(!staged_is_current(&staged, &canon));
        assert_eq!(launch_target(&canon, sim_core::exe::Os::Unix, staged_is_current), canon);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_staging_makes_emulator_emu_exe_and_follows_a_rebuild() {
        let root = std::env::temp_dir().join(format!("sa-copy-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("root");
        let bin = root.join("emu.exe");
        std::fs::write(&bin, b"one").expect("emu");
        let staged = stage_emulator_copy(&bin).expect("staged");
        assert_eq!(staged, root.join("emulator").join("emu.exe"));
        assert_eq!(std::fs::read(&staged).expect("read"), b"one");
        assert_eq!(stage_emulator_copy(&bin).expect("again"), staged);
        // A rebuilt emu of another length is copied over.
        std::fs::write(&bin, b"three").expect("rebuilt");
        stage_emulator_copy(&bin).expect("recopied");
        assert_eq!(std::fs::read(&staged).expect("read"), b"three");
        // Already under emulator/: as is.
        assert_eq!(stage_emulator_copy(&staged).expect("as is"), staged);
        assert!(stage_emulator_copy(&root.join("none.exe")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn staging_links_emu_once_and_follows_a_rebuild() {
        use sim_core::hostfs::MetadataExt;
        let root = std::env::temp_dir().join(format!("sa-stage-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("root");
        // Staging works on the real path (macOS's temp dir is behind the /var symlink).
        let root = std::fs::canonicalize(&root).expect("canonical");
        let bin = root.join("emu");
        std::fs::write(&bin, b"one").expect("emu");
        let ino = |p: &Path| std::fs::metadata(p).expect("stat").ino();
        let staged = stage_emulator_path(&bin).expect("staged");
        assert_eq!(staged, root.join("emulator/emu"));
        assert_eq!(ino(&staged), ino(&bin), "a hard link, not a copy");
        assert_eq!(stage_emulator_path(&bin).expect("again"), staged, "kept when current");
        // A rebuild writes a new file (cargo replaces it): the link moves to it.
        std::fs::remove_file(&bin).expect("rm");
        std::fs::write(&bin, b"two").expect("rebuilt");
        assert_ne!(ino(&staged), ino(&bin));
        stage_emulator_path(&bin).expect("relinked");
        assert_eq!(std::fs::read(&staged).expect("read"), b"two");
        assert_eq!(std::fs::read_dir(root.join("emulator")).expect("dir").count(), 1, "no temporary left");
        // Already under `emulator`: run as is.
        assert_eq!(stage_emulator_path(&staged).expect("as is"), staged);
        // Missing: an error, so the caller falls back.
        assert!(stage_emulator_path(&root.join("none/emu")).is_err());
        // A relative symlink to emu stages its target, never a dangling link to the symlink.
        let linked = root.join("bin");
        std::fs::create_dir_all(&linked).expect("bin dir");
        std::os::unix::fs::symlink("../emu", linked.join("emu")).expect("symlink");
        let via = stage_emulator_path(&linked.join("emu")).expect("via symlink");
        assert_eq!(via, staged);
        // Doctor's preview of the symlinked emu is the path the launch stages.
        assert_eq!(preview_launch(linked.join("emu")), Some(staged.clone()));
        assert_eq!(std::fs::read(&via).expect("runs"), b"two");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_release_emu_older_than_its_sources_is_called_out() {
        let root = PathBuf::from("/tmp").join(format!("sa-stale-{}", std::process::id()));
        let src = root.join("apps/emu/src");
        std::fs::create_dir_all(&src).expect("src");
        let emu = root.join("emu");
        std::fs::write(&emu, b"bin").expect("emu");
        std::fs::File::options()
            .write(true)
            .open(&emu)
            .and_then(|f| f.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)))
            .expect("age it");
        assert_eq!(stale_note(&emu, &root), None, "no sources newer");
        std::fs::write(src.join("main.rs"), b"fn main() {}").expect("source");
        let note = stale_note(&emu, &root).expect("stale");
        assert!(note.contains("cargo build --release -p simee-emu") && note.contains("SIMEE_EMU"), "{note}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A running instance's serial and its advertisement file, from a fake emulator for `avd`.
    fn serial_of(f: &Fixture, avd: &str) -> (crate::testing::FakeEmulator, String, PathBuf) {
        let fake = fake_emulator(&f.android, avd);
        let ad = f.android.running_dir.clone().expect("running").join(format!("pid_{}.ini", std::process::id()));
        let serial = f.android.running_serials().into_iter().find(|(a, _)| a == avd).expect("advertised").1;
        (fake, serial, ad)
    }

    #[test]
    fn an_adb_serial_resolves_to_its_running_avd_and_an_avd_named_like_one_wins() {
        let image = "system-images;android-36;google_apis;arm64-v8a";
        let f = fixture("serial");
        f.android.create("phone", image, None).expect("phone");
        let (_fake, serial, ad) = serial_of(&f, "phone");
        assert_eq!(f.android.device(&serial).expect("by serial").info.udid, "phone");
        assert!(f.android.device(&serial).expect("by serial").running.is_some());
        let err = f.android.device("emulator-1").map(|d| d.info.udid).expect_err("no instance on that port");
        assert!(err.contains(&format!("{serial} (phone)")), "{err}");

        // An AVD named like a serial that is not running: its name wins over the other AVD's port.
        f.android.create(&serial, image, None).expect("lookalike");
        let d = f.android.device(&serial).expect("the AVD of that name");
        assert_eq!((d.info.udid.as_str(), d.running.is_none()), (serial.as_str(), true));

        // The same AVD running on its own port: found by name, with no recursion.
        let text = std::fs::read_to_string(&ad).expect("ad").replace("avd.name=phone", &format!("avd.name={serial}"));
        std::fs::write(&ad, text).expect("rewrite");
        let d = f.android.device(&serial).expect("running lookalike");
        assert_eq!((d.info.udid.as_str(), d.running.is_some()), (serial.as_str(), true));
    }

    #[test]
    fn an_avd_named_like_a_serial_boots_by_name_when_nothing_runs_there() {
        let f = fixture("serialname");
        f.android.create("emulator-5554", "system-images;android-36;google_apis;arm64-v8a", None).expect("avd");
        let d = f.android.device("emulator-5554").expect("by name");
        assert_eq!((d.info.udid.as_str(), d.running.is_none()), ("emulator-5554", true));
        assert_eq!(f.android.avd_of_serial("emulator-5554"), None);
    }

    #[cfg(unix)]
    #[test]
    fn display_input_is_refused_before_any_touch_when_emu_serves_no_socket() {
        let f = fixture("nosock");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let mut d = f.android.device("phone").expect("phone");
        d.running = Some(Running { pid: 4242, avd_name: "phone".into(), console_port: 5750, adb_port: 5751, avd_dir: None, simee: true });
        // A refusal from the check (not a failed touch) is what lets `auto` fall back to adb.
        let err = d.check_display_input().expect_err("no socket");
        assert!(err.contains("no display socket"), "{err}");
        let socket = display::socket(&d.avd().expect("avd").dir);
        std::fs::create_dir_all(socket.parent().expect("dir")).expect("state dir");
        let _listener = emu_avd::display_link::Listener::bind(&socket).expect("bind");
        d.check_display_input().expect("served");
    }

    #[test]
    fn stock_emulator_devices_refuse_display_only_operations_clearly() {
        let f = fixture("stockrun");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let mut d = f.android.device("phone").expect("phone");
        d.running = Some(Running { pid: 4242, avd_name: "phone".into(), console_port: 5750, adb_port: 5751, avd_dir: None, simee: false });
        let err = d.touch(1.0, 1.0, Phase::Down).expect_err("stock has no display socket");
        assert!(err.contains("stock emulator") && err.contains("emulator-5750") && err.contains("needs simee's emu"), "{err}");
        assert!(err.contains("simee boot phone"), "{err}");
        assert_eq!(d.running.as_ref().map(Running::emulator), Some("stock"));
    }

    #[test]
    fn running_devices_say_which_emulator_runs_them() {
        let f = fixture("runner");
        let run = |name: &str, simee| Running { pid: 1, avd_name: name.into(), console_port: 5750, adb_port: 5751, avd_dir: None, simee };
        let running = [run("a", true), run("b", false)];
        let runner = |n| f.android.describe_in(n, None, &running).info.runner;
        assert_eq!((runner("a"), runner("b"), runner("c")), (Some(Runner::Simee), Some(Runner::Stock), None));
    }

    #[test]
    fn stock_shutdown_refuses_a_pid_that_is_no_longer_its_qemu() {
        let f = fixture("stockkill");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let mut d = f.android.device("phone").expect("phone");
        // A PID that is some other program now (as after a reuse): a `sleep` this test started.
        let mut other = Command::new("sleep").arg("30").spawn().expect("sleep");
        d.running = Some(Running {
            pid: other.id() as i32,
            avd_name: "phone".into(),
            console_port: 5750,
            adb_port: 5751,
            avd_dir: None,
            simee: false,
        });
        let err = d.shutdown().expect_err("not its qemu");
        let alive = other.try_wait().expect("wait").is_none();
        let _ = other.kill();
        let _ = other.wait();
        assert!(alive, "the unrelated process was not signaled");
        assert!(err.contains("no longer looks like the stock emulator") && err.contains("not signaling"), "{err}");
    }

    #[test]
    fn a_guest_that_never_finishes_its_sync_holds_nothing_up_past_the_limit() {
        let f = fixture("synchang");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let adb = crate::testing::fake_adb(&f.android);
        let _emulator = fake_emulator(&f.android, "phone");
        let d = f.android.device("phone").expect("phone");
        f.android.sync_guest(&d, Duration::from_secs(20)).expect("synced");
        assert_eq!(adb.calls(), ["shell sync"]);
        adb.put("sync.hangs", b"");
        let (limit, started) = (Duration::from_millis(500), Instant::now());
        let err = f.android.sync_guest(&d, limit).expect_err("it hangs");
        // The fake hangs for 30 s: well under that, on a busy host too.
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
        assert!(err.contains("500ms"), "{err}");
    }

    #[test]
    fn shutdown_and_delete_stop_the_head_unit_and_its_forward() {
        let f = fixture("dhugone");
        let fake = crate::testing::fake_adb(&f.android);
        let program = f.root.join("sdk").join(dhu::EXECUTABLE);
        std::fs::create_dir_all(program.parent().expect("auto dir")).expect("auto dir");
        crate::testing::write_script(&program, "cat > /dev/null\n");
        let adb = apps::Adb::bound(f.android.adb().expect("adb"), "emulator-5556".into());
        let options = dhu::Options { startup: Duration::from_millis(200), redirect: false, ..dhu::Options::default() };
        let gone = |pid: u32| !Command::new("kill").args(["-0", &pid.to_string()]).status().expect("kill").success();
        for (name, deleted) in [("down", false), ("gone", true)] {
            f.android.create(name, "system-images;android-36;google_apis;arm64-v8a", None).expect("avd");
            let d = f.android.device(name).expect("device");
            let p = dhu::start(&program, &adb, &d.avd.as_ref().expect("avd").dir.join("simee"), &options).expect("head unit");
            assert_eq!(fake.forwards().len(), 1);
            if deleted {
                f.android.delete(&d).expect("delete");
                assert!(f.android.device(name).is_err(), "the AVD is gone");
            } else {
                // The emulator was already down: its part refuses, and the head unit still goes.
                assert!(f.android.shutdown(&d).expect_err("not running").contains("isn't running"));
                assert_eq!(d.head_unit(), Ok(None));
            }
            assert!(gone(p.pid), "{name}: the DHU (PID {}) was stopped", p.pid);
            // The script's `cat` is a child, not the recorded PID: it must not outlive it.
            assert!(!dhu::group_alive(p.pid), "{name}: nothing the DHU started survives (group {})", p.pid);
            assert!(fake.forwards().is_empty(), "{name}: its forward was removed: {:?}", fake.forwards());
        }
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn the_stale_check_sees_a_release_emu_through_a_dotdot_target() {
        let root = PathBuf::from("/tmp").join(format!("sa-canon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("target/release")).expect("dirs");
        std::fs::create_dir_all(root.join("crates/x")).expect("dirs");
        std::fs::write(root.join("target/release/emu"), b"").expect("emu");
        let canonical = std::fs::canonicalize(root.join("target/release/emu")).expect("canonical");
        // `CARGO_MANIFEST_DIR/../../target` is not normalized; the executable's path is.
        let target = root.join("crates/x/../../target");
        assert!(is_checkout_release(&canonical, &target));
        assert!(!is_checkout_release(&canonical.with_file_name("elsewhere").join("emu"), &target));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn runtimes_are_installed_system_images() {
        let f = fixture("runtimes");
        let rts = f.android.runtimes();
        let ids: Vec<&str> = rts.iter().map(|r| r.identifier.as_str()).collect();
        assert_eq!(
            ids,
            [
                "system-images;android-33;google_apis;arm64-v8a",
                "system-images;android-34;android-wear;arm64-v8a",
                "system-images;android-36;google_apis;arm64-v8a"
            ]
        );
        assert_eq!((rts[2].name.as_str(), rts[2].version.as_str(), rts[2].platform), ("Android 36 (google_apis)", "36", Platform::Android));
    }

    #[test]
    fn foldables_follow_their_hardware_definition() {
        let f = fixture("foldables");
        let image = "system-images;android-36;google_apis;arm64-v8a";
        let duo = f.android.create_device("duo", image, None, Some("duo"), None).expect("duo");
        assert_eq!(duo.form_factor, Some(FormFactor::Foldable), "a foldable without being told");
        let avd = f.android.env.load("duo").expect("load");
        assert_eq!((avd.lcd(), avd.get("hw.device.name")), ((2784, 1800, 401), Some("surface_duo")));
        assert_eq!(avd.profile().fold.map(|f| (f.folded_width, f.folded_height)), Some((1350, 1800)));
        f.android.create_device("pf", image, Some(FormFactor::Foldable), Some("pixel_fold"), None).expect("pixel fold");
        assert_eq!(f.android.env.load("pf").expect("load").get("hw.displayRegion.0.1.height"), Some("2092"));
        let err = f.android.create_device("x", image, Some(FormFactor::Tablet), Some("duo"), None).expect_err("not a tablet");
        assert_eq!(err, "Dual-screen (Surface Duo-style) is a foldable, not tablet");
        let err = f.android.create_device("x", image, None, Some("pixel_9"), None).expect_err("unknown");
        assert_eq!(err, "unknown device `pixel_9` (foldables: pixel_fold, surface_duo)");
    }

    #[test]
    fn created_avds_list_as_labeled_android_devices() {
        let f = fixture("create");
        let phone = f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        assert_eq!(
            (phone.platform, phone.form_factor, phone.label()),
            (Platform::Android, Some(FormFactor::Phone), "Android · Phone".to_owned())
        );
        assert_eq!(phone.runtime_id, "system-images;android-36;google_apis;arm64-v8a");
        let fold = f.android.create("fold", "system-images/android-36/google_apis/arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        assert_eq!(fold.form_factor, Some(FormFactor::Foldable));
        let watch = f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        assert_eq!(watch.label(), "Wear OS · Watch");
        let devices = f.android.devices();
        assert_eq!(devices.iter().map(|d| d.udid.as_str()).collect::<Vec<_>>(), ["fold", "phone", "watch"]);
        assert!(devices.iter().all(|d| d.state == DeviceState::Shutdown && d.available));
        let d = f.android.device("watch").expect("watch");
        assert_eq!(d.profile().expect("profile").shape, sim_core::form_factor::Shape::Round);
        assert_eq!(d.screen_size(), Ok((454, 454)));
        assert!(f.android.device("nope").expect_err("missing").contains("no device matches `nope`"));
        assert!(f.android.device("booted").is_err(), "nothing is running");
    }

    #[test]
    fn create_rejects_form_factors_the_image_cant_boot() {
        let f = fixture("reject");
        let wear = "system-images;android-34;android-wear;arm64-v8a";
        let err = f.android.create("t", wear, Some(FormFactor::Tablet)).expect_err("tablet from a Wear image");
        assert_eq!(err, format!("system image `{wear}` (tag `android-wear`) boots Wear OS · Watch devices, not tablet"));
        let err = f.android.create("v", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Vision)).expect_err("vision");
        assert!(err.ends_with("(tag `google_apis`) boots Android · Phone devices, not vision"), "{err}");
        assert!(f.android.create("x", "android-36", None).expect_err("bad image").contains("should look like"));
        assert!(f.android.devices().is_empty(), "nothing was written");
    }

    #[test]
    fn create_refuses_an_image_that_isnt_installed_and_writes_nothing() {
        let f = fixture("missing");
        let err = f.android.create("smoke-a", "system-images;android-99;google_apis;arm64-v8a", None).expect_err("not installed");
        assert!(err.contains("isn't installed") && err.contains("emu -provision 99 -tag google_apis"), "{err}");
        assert!(f.android.devices().is_empty());
        let entries = |p: &Path| std::fs::read_dir(p).map(|d| d.flatten().count()).unwrap_or(0);
        assert_eq!(entries(&f.android.env.avd_home), 0, "no .ini and no .avd directory");
        let err = f.android.create("smoke-b", "system-images;android-36;google_apis;x86_64", None).expect_err("wrong abi");
        assert!(err.contains("for API 36 google_apis: system-images;android-36;google_apis;arm64-v8a"), "{err}");
    }

    #[test]
    fn stopped_devices_refuse_running_only_operations() {
        let f = fixture("stopped");
        f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        let d = f.android.device("watch").expect("watch");
        assert_eq!(d.rotate(&f.android), Err("watch isn't running; boot it first".into()));
        assert_eq!(d.touch(1.0, 1.0, Phase::Down), Err("watch isn't running; boot it first".into()), "not a socket error");
        assert_eq!(d.rotary(1), Err("watch isn't running; boot it first".into()));
        assert!(d.fold(90.0).expect_err("not a foldable").starts_with("folding needs a foldable (Hinge); watch is Wear OS · Watch"));
        assert!(d.button(Button::Siri, Direction::Down).expect_err("no Siri").contains("doesn't exist on Android"));
        f.android.delete(&d).expect("delete");
        assert!(f.android.devices().is_empty());
    }

    #[test]
    fn non_ascii_text_is_pasted_through_the_clipboard() {
        let f = fixture("paste");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        // Text with a character the keys can't type is pasted whole (#1410), but for its control keys.
        assert_eq!(d.type_text(&f.android, "a\u{e9}b\n", false, Duration::ZERO), Ok(false));
        assert_eq!(
            wait_for(&fake.console, 3),
            ["clipboard set-hex 61c3a962", "clipboard status", "event send EV_KEY:28:1 EV_KEY:28:0"],
            "the pasted text stays on the clipboard: no save, no restore"
        );
        // Paste is KEYCODE_PASTE injected over adb (API 31-33's keyboard has no Ctrl), once.
        assert_eq!(adb.calls(), ["shell input keyevent 279"]);
        // Plain ASCII never touches the clipboard.
        assert_eq!(d.type_text(&f.android, "a", true, Duration::ZERO), Ok(false), "nothing pasted, nothing restored");
        let log = wait_for(&fake.console, 4);
        assert_eq!(log.len(), 4, "no line after the fourth: {log:?}");
        assert!(!log.last().expect("last").starts_with("clipboard"));
    }

    /// A control key between two pastes (`olé\nnaïve`) goes out in the text's order: the first
    /// paste is pressed before Enter, and Enter before the second text is set. Whether the guest
    /// applies them in that order needs a device (#1420).
    #[test]
    fn a_control_key_between_pastes_goes_out_in_order() {
        let f = fixture("paste-order");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let log = f.root.join("sdk/platform-tools/adb.log");
        *fake.trail.lock().expect("trail") = Some(log.clone());
        let d = f.android.device("booted").expect("the running device is `booted`");
        assert_eq!(d.type_text(&f.android, "ol\u{e9}\nna\u{ef}ve", false, Duration::ZERO), Ok(false));
        let text = std::fs::read_to_string(&log).expect("log");
        // adb lines start `-s <serial>`; the console's `console`.
        let calls: Vec<&str> =
            text.lines().map(|l| l.strip_prefix("console ").unwrap_or_else(|| l.splitn(3, ' ').nth(2).unwrap_or(l))).collect();
        assert_eq!(
            calls,
            [
                "clipboard set-hex 6f6cc3a9",
                "clipboard status",
                "shell input keyevent 279",
                "event send EV_KEY:28:1 EV_KEY:28:0",
                "clipboard set-hex 6e61c3af7665",
                "clipboard status",
                "shell input keyevent 279",
            ]
        );
    }

    /// The guest catches up on each side of a paste (#1120): Paste waits for the guest to set its
    /// clip, and Enter after a paste waits for the input method to see it. Without the pauses
    /// Enter went out within milliseconds of the clip's delivery, and on API 36 an autocorrecting
    /// field lost the Enter or the pasted word.
    #[test]
    fn a_key_after_a_paste_waits_for_the_guest_to_catch_up() {
        let f = fixture("paste-settle");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        assert_eq!(d.type_text(&f.android, "ol\u{e9}\nna\u{ef}ve", false, Duration::ZERO), Ok(false));
        let at = fake.console_at.lock().expect("at").clone();
        let when = |what: &str| at.iter().find(|(_, l)| l == what).map(|(t, _)| *t).unwrap_or_else(|| panic!("no {what:?} in {at:?}"));
        let delivered = when("clipboard status");
        let enter = when("event send EV_KEY:28:1 EV_KEY:28:0");
        assert!(
            enter.duration_since(delivered) >= 2 * textedit::ANDROID_PASTE_SETTLE,
            "Enter {:?} after the first clip was delivered: a pause before Paste and one after",
            enter.duration_since(delivered)
        );
    }

    #[test]
    fn mode_chooses_keys_or_paste_and_clear_and_select_send_chords() {
        let f = fixture("type-mode");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        // keys: a character with no key fails before anything is sent.
        // A made-up password: the error names the position, never what was typed.
        let err = d.type_text_as(&f.android, "pw\u{e9}secret", TypeMode::Keys, false, Duration::ZERO).expect_err("no key");
        assert_eq!(err, "character 3 has no key on the US layout");
        assert!(["\u{e9}", "e9", "233", "secret", "pw"].iter().all(|leak| !err.contains(leak)), "the error repeats typed text");
        assert!(fake.console.lock().expect("log").is_empty());
        // paste: ASCII goes through the clipboard too.
        assert_eq!(d.type_text_as(&f.android, "hi", TypeMode::Paste, false, Duration::ZERO), Ok(false));
        let log = wait_for(&fake.console, 2);
        assert_eq!(log, ["clipboard set-hex 6869", "clipboard status"]);
        assert_eq!(adb.calls(), ["shell input keyevent 279"]);
        fake.console.lock().expect("log").clear();
        assert_eq!(d.clear_text(&f.android), Ok(None), "Ctrl+A needs no read-back");
        let adb_log = std::fs::read_to_string(f.root.join("sdk/platform-tools/adb.log")).unwrap_or_default();
        assert!(!adb_log.contains("uiautomator"), "API 36: no read, so no adb call for one: {adb_log}");
        let log = wait_for(&fake.console, 6);
        assert_eq!(log[0], "event send EV_KEY:29:1");
        assert_eq!(log[1], "event send EV_KEY:30:1");
        assert_eq!(log[5], "event send EV_KEY:111:0", "Delete");
        fake.console.lock().expect("log").clear();
        d.select_text(&f.android, Extent::Left, 2).expect("select");
        let log = wait_for(&fake.console, 6);
        assert_eq!(log[0], "event send EV_KEY:42:1");
        assert_eq!(log[1], "event send EV_KEY:105:1", "left arrow");
        assert_eq!(log[5], "event send EV_KEY:42:0");
        // With a caret after text, Shift+Left and Right first (#5853); not where a selection is there
        // to extend, nor for `all`.
        let sent = |caret: &str, extent| {
            std::fs::write(f.root.join("sdk/platform-tools/caret"), caret).expect("caret");
            fake.console.lock().expect("log").clear();
            d.select_text(&f.android, extent, 1).expect("select");
            sent_codes(&wait_for(&fake.console, 4))
        };
        let (shift, left, right) = (42, 105, 106);
        let chord = vec![shift, left, left, shift];
        let after_text = sent("  mCursorSelStart=11 mCursorSelEnd=11\n", Extent::Left);
        assert_eq!(after_text, [chord.clone(), vec![right, right], chord.clone()].concat());
        assert_eq!(sent("  mCursorSelStart=11 mCursorSelEnd=8\n", Extent::Left), chord);
        assert_eq!(sent("  mCursorSelStart=11 mCursorSelEnd=11\n", Extent::All), [KEY_CTRL, 30, 30, KEY_CTRL]);
    }

    /// The Linux key codes `d.clear_text` and `d.select_text` sent, from the fake emulator's log.
    fn sent_codes(log: &[String]) -> Vec<u16> {
        log.iter().filter_map(|l| l.strip_prefix("event send EV_KEY:")?.split(':').next()?.parse().ok()).collect()
    }

    const KEY_CTRL: u16 = 29;
    const KEY_ALT: u16 = 56;
    const KEY_HOME: u16 = 102;
    const KEY_END: u16 = 107;

    #[test]
    fn below_api_34_clear_and_select_take_the_alt_path() {
        let f = fixture("alt-path");
        f.android.create("old", "system-images;android-33;google_apis;arm64-v8a", None).expect("api 33");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "old");
        let d = f.android.device("booted").expect("the running device is `booted`");
        let Ok(Some(ClearOutcome::Unverified { why })) = d.clear_text(&f.android) else { panic!("no dump: a warning, not null") };
        assert!(why.contains("null root node"), "uiautomator's reason is kept: {why}");
        // Alt+Right, Alt+Down, Shift+Alt+Up, Shift+Alt+Left with each modifier pressed once (#2213),
        // then Backspace: 12 + 2 reports.
        let log = wait_for(&fake.console, 14);
        let codes = sent_codes(&log);
        assert!(codes.contains(&KEY_ALT), "{codes:?}");
        assert!(codes.contains(&14), "Backspace, not Delete: {codes:?}");
        assert!(!codes.contains(&KEY_CTRL) && !codes.contains(&111), "{codes:?}");
        fake.console.lock().expect("log").clear();
        for extent in [Extent::All, Extent::LineStart, Extent::LineEnd] {
            // The input method is still taking the text typed before: the chord waits (#2213).
            let started = std::time::Instant::now();
            d.select_text(&f.android, extent, 1).expect("select");
            assert!(started.elapsed() >= textedit::ANDROID_SELECT_SETTLE, "a select settles first");
        }
        let log = wait_for(&fake.console, 20);
        let codes = sent_codes(&log);
        assert!(codes.contains(&KEY_ALT), "{codes:?}");
        assert!(!codes.contains(&KEY_CTRL) && !codes.contains(&KEY_HOME) && !codes.contains(&KEY_END), "{codes:?}");
        assert!(d.select_text(&f.android, Extent::WordLeft, 1).expect_err("no Ctrl").contains("needs Ctrl"));
        // With a read-back, a field the chord left alone (#1831's wrapped recipient) gets a line
        // delete per screen line until it reads empty, and none after (one more takes a chip).
        let lines = ["someone@exampl", "e-subdomain.ex", "ample.com"];
        let backspaces = || fake.console.lock().expect("log").iter().filter(|l| *l == "event send EV_KEY:14:1").count();
        fake.console.lock().expect("log").clear();
        let mut read = || Ok(lines[..lines.len().saturating_sub(backspaces().saturating_sub(1))].concat());
        assert_eq!(d.clear_text_reading(&f.android, &mut read), Ok(Some(ClearOutcome::Emptied { presses: 3 })));
        assert_eq!(backspaces(), 4, "the chord's Backspace and 3 line deletes");
        let codes = sent_codes(&fake.console.lock().expect("log"));
        assert_eq!(codes[codes.len() - 6..], [KEY_ALT, 106, 106, 14, 14, KEY_ALT], "Alt+Right, Alt+Backspace");
    }

    #[test]
    fn below_api_34_clear_reads_the_focused_field_back_through_uiautomator() {
        let f = fixture("alt-read");
        f.android.create("old", "system-images;android-33;google_apis;arm64-v8a", None).expect("api 33");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "old");
        let d = f.android.device("booted").expect("the running device is `booted`");
        let dump = |text: &str| {
            let node = format!(
                r#"<node index="0" text="{text}" class="android.widget.EditText" focused="true" password="false" bounds="[0,0][9,9]" />"#
            );
            std::fs::write(
                f.root.join("sdk/platform-tools/ui.dump"),
                format!("<?xml version='1.0' ?><hierarchy rotation=\"0\">{node}</hierarchy>\n@simee:ime\n  mCurrentTextBoxAttribute:\n    hintText=To label=null\n"),
            )
            .expect("dump");
        };
        dump("To");
        assert_eq!(d.clear_text(&f.android), Ok(Some(ClearOutcome::Emptied { presses: 0 })), "the hint shows: empty, no line delete");
        assert!(
            std::fs::read_to_string(f.root.join("sdk/platform-tools/adb.log"))
                .expect("adb log")
                .contains("uiautomator dump /data/local/tmp/simee-clear-")
        );
        fake.console.lock().expect("log").clear();
        dump("abc");
        let kept = d.clear_text(&f.android).expect("clear").expect("an outcome");
        assert_eq!(kept, ClearOutcome::Kept { text: "abc".into(), presses: 1 }, "one line delete that changed nothing, then stop");
        assert!(kept.warning().expect("warns").contains("kept 3 characters"));
        let backspaces = fake.console.lock().expect("log").iter().filter(|l| *l == "event send EV_KEY:14:1").count();
        assert_eq!(backspaces, 2, "the chord's Backspace and one line delete");
    }

    #[test]
    fn an_unknown_image_level_asks_the_guest_and_without_an_answer_takes_the_alt_path() {
        let f = fixture("alt-unknown");
        f.android.create("odd", "system-images;android-36;google_apis;arm64-v8a", None).expect("avd");
        let adb = crate::testing::fake_adb(&f.android);
        let platform_tools = f.root.join("sdk/platform-tools");
        // The image no longer says its level (a missing source.properties).
        std::fs::remove_file(f.root.join("sdk/system-images/android-36/google_apis/arm64-v8a/source.properties")).expect("rm");
        let fake = fake_emulator(&f.android, "odd");
        let d = f.android.device("booted").expect("the running device is `booted`");
        let clear_codes = |n: usize| {
            fake.console.lock().expect("log").clear();
            d.clear_text(&f.android).expect("clear");
            sent_codes(&wait_for(&fake.console, n))
        };
        // The guest says API 33: no Ctrl.
        std::fs::write(platform_tools.join("sdk"), "33\n").expect("sdk");
        let codes = clear_codes(8);
        assert!(!codes.contains(&KEY_CTRL), "{codes:?}");
        assert!(adb.calls().iter().any(|c| c == "shell getprop ro.build.version.sdk"), "{:?}", adb.calls());
        // The guest says API 36: Ctrl.
        std::fs::write(platform_tools.join("sdk"), "36\n").expect("sdk");
        assert!(clear_codes(4).contains(&KEY_CTRL));
        // Neither knows: Alt, never a Ctrl chord that would type its letter.
        std::fs::write(platform_tools.join("sdk"), "unknown\n").expect("sdk");
        let codes = clear_codes(8);
        assert!(!codes.contains(&KEY_CTRL) && codes.contains(&KEY_ALT), "{codes:?}");
        // A word step then says the level is unknown, not that the image is older than API 34.
        let err = d.select_text(&f.android, Extent::WordLeft, 1).expect_err("no Ctrl");
        assert!(err.contains("couldn't be determined") && !err.contains("before API 34"), "{err}");
    }

    #[test]
    fn restore_clipboard_puts_the_old_contents_back_after_the_paste() {
        let f = fixture("paste-restore");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        d.console(&["clipboard set-hex 6869".into()]).expect("seed");
        assert_eq!(d.type_text(&f.android, "\u{e9}", true, Duration::ZERO), Ok(true));
        let log = wait_for(&fake.console, 5);
        assert_eq!(log[1..], ["clipboard get-hex", "clipboard set-hex c3a9", "clipboard status", "clipboard set-hex 6869",]);
        assert_eq!(adb.calls(), ["shell input keyevent 279"], "pasted before the restore");
    }

    #[test]
    fn paste_waits_for_the_guest_to_take_the_text_and_says_why_it_gave_up() {
        let f = fixture("paste-pending");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        let short = Duration::from_millis(100);
        for (status, why) in [("pending", "the guest hasn't taken it"), ("no-guest", "clipboard agent isn't connected")] {
            *fake.clipboard_status.lock().expect("status") = status.into();
            let err = d.type_text_within(&f.android, "\u{e9}", TypeMode::Auto, true, Duration::ZERO, short).expect_err("not delivered");
            assert!(err.contains("wasn't delivered") && err.contains(why) && err.contains("wasn't pasted"), "{err}");
            // The paste never happened, and the old clipboard went back.
            let log = fake.console.lock().expect("log").clone();
            assert!(adb.calls().is_empty(), "no paste: {log:?}");
            assert_eq!(log.last().map(String::as_str), Some("clipboard set-hex"), "restored");
            fake.console.lock().expect("log").clear();
        }
        // It delivers while the poll is running.
        *fake.clipboard_status.lock().expect("status") = "pending".into();
        let flip = fake.clipboard_status.clone();
        std::thread::spawn(move || {
            sleep(Duration::from_millis(80));
            *flip.lock().expect("status") = "delivered".into();
        });
        d.type_text_within(&f.android, "\u{e9}", TypeMode::Auto, false, Duration::ZERO, Duration::from_secs(5)).expect("delivered in time");
        assert_eq!(adb.calls(), ["shell input keyevent 279"], "then it pasted");
    }

    #[test]
    fn a_failed_paste_and_a_failed_restore_are_both_reported() {
        let f = fixture("paste-both");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        *fake.clipboard_status.lock().expect("status") = "pending".into();
        fake.clipboard_fails_after.store(1, std::sync::atomic::Ordering::SeqCst);
        let err = d
            .type_text_within(&f.android, "\u{e9}", TypeMode::Auto, true, Duration::ZERO, Duration::from_millis(50))
            .expect_err("both fail");
        assert!(err.contains("wasn't delivered") && err.contains("also, the clipboard wasn't restored"), "{err}");
    }

    #[test]
    fn a_later_paste_that_times_out_says_what_was_already_typed() {
        let f = fixture("paste-partial");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        *fake.clipboard_status.lock().expect("status") = "pending".into();
        let err = d
            .type_text_within(&f.android, "\n\u{e9}", TypeMode::Auto, false, Duration::ZERO, Duration::from_millis(50))
            .expect_err("not delivered");
        assert!(err.contains("the first 1 of 2 parts were already typed"), "{err}");
        let err = d
            .type_text_within(&f.android, "\u{e9}", TypeMode::Auto, false, Duration::ZERO, Duration::from_millis(50))
            .expect_err("not delivered");
        assert!(!err.contains("already typed"), "nothing was typed before: {err}");
    }

    #[test]
    fn a_failed_restore_alone_says_the_text_was_typed() {
        let f = fixture("paste-restore-only");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        fake.clipboard_fails_after.store(1, std::sync::atomic::Ordering::SeqCst);
        let err = d
            .type_text_within(&f.android, "\u{e9}", TypeMode::Auto, true, Duration::ZERO, Duration::from_secs(5))
            .expect_err("restore fails");
        assert!(err.starts_with("the text was typed, but the clipboard wasn't restored"), "{err}");
    }

    #[test]
    fn pasting_on_a_stock_emulator_says_it_needs_simee() {
        let f = fixture("paste-stock");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let _adb = crate::testing::fake_adb(&f.android);
        let _fake = fake_stock_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        assert!(d.type_text(&f.android, "\u{e9}", false, Duration::ZERO).expect_err("refused").contains("pasting text needs simee's emu"));
        assert!(d.type_text(&f.android, "\u{e9}", true, Duration::ZERO).expect_err("refused").contains("needs simee's emu"));
        d.type_text(&f.android, "ok", false, Duration::ZERO).expect("ASCII needs no clipboard");
    }

    /// #1515: what a 3D body is drawn from is the AVD's, and an AVD that can't be read says so.
    #[test]
    fn body_live_reads_the_avd_and_says_when_it_cannot() {
        let f = fixture("body-live");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let d = f.android.device("fold").expect("listed");
        let live = d.body_live().expect("read");
        assert_eq!(live.profile.kind.form_factor, FormFactor::Foldable);
        let own = d.profile().expect("profile");
        assert_eq!((live.profile.width, live.profile.height), (own.width, own.height));
        let unread = Device { avd: None, ..d };
        let Err(e) = unread.body_live() else { panic!("no config, no body") };
        assert!(e.contains("can't be read"), "{e}");
    }

    #[test]
    fn running_devices_are_driven_over_console_and_display() {
        let f = fixture("running");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("booted").expect("the running device is `booted`");
        assert_eq!((d.info.udid.as_str(), d.info.state), ("fold", DeviceState::Booted));
        let r = d.running.clone().expect("running");
        assert!(booted(&r, None), "console answers and the display has frames");

        d.type_text(&f.android, "Hi", false, Duration::ZERO).expect("type");
        d.button(Button::Home, Direction::Down).expect("home down");
        d.button(Button::Back, Direction::Up).expect("back up");
        d.key(0x28, Direction::Down).expect("return");
        d.set_location(37.5, -122.25).expect("geo");
        assert_eq!(d.rotate_within(&f.android, Duration::ZERO), Ok(Rotated::default()), "no adb: nothing to report");
        d.fold(90.0).expect("fold");
        assert_eq!(
            wait_for(&fake.console, 10)[1..],
            [
                "event send EV_KEY:42:1 EV_KEY:35:1 EV_KEY:35:0 EV_KEY:42:0",
                "event send EV_KEY:23:1 EV_KEY:23:0",
                "event send EV_KEY:KEY_HOME:1",
                "event send EV_KEY:KEY_BACK:0",
                "event send EV_KEY:28:1",
                "geo fix -122.25 37.5",
                "rotate",
                "sensor set hinge-angle0 90",
                "fold status",
            ]
        );
        // The pixels come off the display socket (4x2 here); the PNG is the emulator's own (2x1).
        let shot = d.screenshot().expect("screenshot");
        assert_eq!((shot.width, shot.height, shot.rgba[0]), (4, 2, 40));
        let (w, h, png) = d.screenshot_png().expect("png");
        assert_eq!((w, h, sim_core::frame::png_size(&png)), (2, 1, Some((2, 1))));
        let to = f.root.join("shot.png");
        assert_eq!(d.screenshot_png_to(&to), Ok((2, 1)));
        assert!(std::fs::read(&to).expect("written").starts_with(b"\x89PNG"), "the emulator wrote it there");

        d.play(&sim_core::gesture::tap(sim_core::geometry::Point::new(100.0, 200.0), Duration::ZERO)).expect("tap");
        assert_eq!(wait_for(&fake.display, 3), ["hello 4294967295", "touch 100 200 down", "touch 100 200 up"]);
        assert!(d.rotary(1).expect_err("not a watch").starts_with("rotary input needs a Wear OS watch (Rotary input)"));
        assert!(f.android.delete(&d).expect_err("running").contains("is running"));
    }

    /// #1176: several fingers go over the display socket as `touches` lines, down to up in order;
    /// an emu that predates them is refused before any input.
    #[test]
    fn several_fingers_go_down_and_up_together_and_old_emus_refuse() {
        use sim_core::geometry::Point;
        use sim_core::multitouch::Frame;
        let f = fixture("fingers");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        let d = f.android.device("phone").expect("running");
        let frame = |a: f64, b: f64, phase, ms| Frame {
            points: vec![Point::new(a, 500.0), Point::new(b, 500.0)],
            phase,
            delay: Duration::from_millis(ms),
        };
        let frames = [frame(400.0, 600.0, Phase::Down, 0), frame(380.0, 620.0, Phase::Move, 5), frame(380.0, 620.0, Phase::Up, 5)];
        d.play_fingers(&f.android, &frames).expect("pinch");
        assert_eq!(
            wait_for(&fake.display, 3),
            ["touches down 400 500 600 500", "touches move 380 500 620 500", "touches up 380 500 620 500"]
        );
        let one = [Frame { points: vec![Point::new(1.0, 1.0)], phase: Phase::Down, delay: Duration::ZERO }];
        assert!(d.play_fingers(&f.android, &one).expect_err("one finger").contains("takes 2 to 10"));
        drop(fake);
        let g = fixture("oldfingers");
        g.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let old = crate::testing::fake_old_emulator(&g.android, "phone");
        let d = g.android.device("phone").expect("running");
        let e = d.play_fingers(&g.android, &frames).expect_err("old emu");
        assert!(e.contains("predates several fingers at once"), "{e}");
        assert!(old.display.lock().expect("lines").is_empty(), "nothing sent");
    }

    #[test]
    fn concurrent_screenshots_of_one_device_each_get_their_own_file() {
        let f = fixture("shots");
        f.android.create("shots", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _fake = fake_emulator(&f.android, "shots");
        let d = f.android.device("booted").expect("running");
        let results: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..2).map(|_| s.spawn(|| d.screenshot_png())).collect();
            jobs.into_iter().map(|j| j.join().expect("thread")).collect()
        });
        for r in results {
            let (w, h, png) = r.expect("each screenshot succeeds");
            assert_eq!((w, h, sim_core::frame::png_size(&png)), (2, 1, Some((2, 1))));
        }
    }

    /// #1351: a thumbnail under simee is one frame off the display socket, shrunk to the long edge
    /// asked for; under the stock emulator it is the screenshot; a device that isn't running has none.
    #[test]
    fn thumbnails_come_off_the_display_socket_or_the_screenshot() {
        let f = fixture("thumb");
        f.android.create("thumb", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let off = f.android.device("thumb").expect("device");
        assert!(off.thumbnail(240).expect_err("not running").contains("isn't running"), "never boots");
        let fake = fake_emulator(&f.android, "thumb");
        let d = f.android.device("thumb").expect("running");
        // The fake's 4x2 frame, two gray halves, shrunk to a 2-pixel long edge: one pixel per half.
        let t = d.thumbnail(2).expect("thumbnail");
        assert_eq!((t.width, t.height, t.rgba), (2, 1, vec![40, 40, 40, 255, 200, 200, 200, 255]));
        let hello = wait_for(&fake.display, 1);
        assert!(hello[0].starts_with("hello "), "asked for frames at a size: {hello:?}");
        assert!(!fake.console.lock().expect("console").iter().any(|l| l.starts_with("screenshot")), "no full-size screenshot");

        let s = fixture("thumbstock");
        s.android.create("thumbstock", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _stock = fake_stock_emulator(&s.android, "thumbstock");
        let d = s.android.device("thumbstock").expect("running");
        let shot = d.screenshot().expect("stock's own PNG, decoded");
        assert_eq!((shot.width, shot.height, shot.rgba[0]), (2, 1, 9));
        // The stock fake's 2x1 screenshot, already under the long edge.
        let t = d.thumbnail(240).expect("thumbnail");
        assert_eq!((t.width, t.height, t.rgba[0]), (2, 1, 9));
    }

    /// #5152: emu shrinks the frame of a screenshot whose size is a whole factor of the screen's, and
    /// what it sends is taken only when it is what the shape would have made.
    #[test]
    fn a_half_size_screenshot_is_shrunk_by_emu() {
        let f = fixture("half");
        f.android.create("half", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let fake = fake_emulator(&f.android, "half");
        let d = f.android.device("half").expect("running");
        assert_eq!(d.screen_size(), Ok((720, 1280)));
        let scaled = |scale: f64| Shape::new(Some(scale), None, Some("jpeg"), None).expect("shape");
        let shot = |shape: Shape| {
            let Capture { frame, screen, shape: left } = d.screenshot_for(&shape).expect("screenshot");
            assert_eq!(screen, (4, 2), "the screen's own size");
            (frame.width, frame.height, left)
        };
        assert_eq!(shot(scaled(0.5)), (2, 1, scaled(0.5).at_full_size()), "nothing left but the format");
        // This emulator doesn't shrink by 8: its whole frame is shaped here.
        assert_eq!(shot(scaled(0.125)), (4, 2, scaled(0.125)));
        // A 1x1 frame is no whole factor of 4x2 (a turned screen's would not be either): asked again.
        assert_eq!(shot(scaled(0.25)), (4, 2, scaled(0.25)));
        // No whole factor of the LCD: the whole frame from the start.
        assert_eq!(shot(scaled(0.3)), (4, 2, scaled(0.3)));
        assert_eq!(wait_for(&fake.display, 5), ["hello 360", "hello 90", "hello 180", "hello 4294967295", "hello 4294967295"]);
    }

    /// #5152: emu makes the whole picture where it can, and whoever asks is told where it can't.
    #[test]
    fn a_shaped_screenshot_is_encoded_by_emu() {
        let f = fixture("encoded");
        f.android.create("encoded", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let fake = fake_emulator(&f.android, "encoded");
        let d = f.android.device("encoded").expect("running");
        let half = Shape::new(Some(0.5), None, Some("jpeg"), None).expect("shape");
        let shot = d.screenshot_encoded(&half).expect("encoded");
        assert_eq!((shot.screen, shot.image), ((2, 1), (1, 1)));
        assert!(shot.bytes.starts_with(&[0xff, 0xd8]), "a JPEG");
        let line = wait_for(&fake.console, 1).into_iter().find(|l| l.starts_with("screenshot ")).expect("asked");
        assert!(line.ends_with(".jpeg jpeg scale=0.5 80"), "{line}");
        let file = line.split(' ').nth(1).expect("path");
        assert!(!Path::new(file).exists(), "the scratch file is gone");
        let raw = Shape::new(None, None, Some("raw"), None).expect("raw");
        assert_eq!(d.screenshot_encoded(&raw), None, "raw rows come off the socket");
        let hash = d.screenshot_encoded(&Shape::new(None, None, Some("hash"), None).expect("hash")).expect("hashed by emu");
        assert_eq!((hash.screen, hash.image, hash.bytes.len()), ((2, 1), (2, 1), 16), "digits, no pixels");
        // An emu from before this writes its PNG and names no image.
        assert_eq!(shot_sizes("/tmp/a.jpeg (1080x2400, frame 7)"), None);
        assert_eq!(shot_sizes("/tmp/a (b)/c.jpeg (1080x2400, frame 7, image 540x1200)"), Some(((1080, 2400), (540, 1200))));

        let s = fixture("encodedstock");
        s.android.create("encodedstock", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _stock = fake_stock_emulator(&s.android, "encodedstock");
        assert_eq!(s.android.device("encodedstock").expect("running").screenshot_encoded(&half), None);
    }

    /// A fake `adb` whose `dumpsys window displays` answers `before` the first time and `after`
    /// from then on (each with the focused app and its orientation, as an API 35 guest dumps them).
    fn fake_dumpsys(f: &Fixture, before: (&str, &str, i32, u32), after: (&str, &str, i32, u32)) {
        fake_dumpsys_reads(f, false, &[before, after]);
    }

    /// A fake `adb` whose `dumpsys window displays` answers `reads` in turn, the last from then
    /// on, with auto-rotate off when `locked`.
    fn fake_dumpsys_reads(f: &Fixture, locked: bool, reads: &[(&str, &str, i32, u32)]) {
        fake_dumpsys_reads_slow_first(f, locked, reads, "0");
    }

    /// [`fake_dumpsys_reads`] whose first read, the one before the turn, takes `delay` seconds.
    fn fake_dumpsys_reads_slow_first(f: &Fixture, locked: bool, reads: &[(&str, &str, i32, u32)], delay: &str) {
        let dir = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        let mode = if locked { "USER_ROTATION_LOCKED" } else { "USER_ROTATION_FREE" };
        for (n, (package, activity, orientation, rotation)) in reads.iter().enumerate() {
            let dump = format!(
                "  mFocusedApp=ActivityRecord{{9a3b2c1 u0 {package}/{activity} t3}}\n  DisplayRotation\n    mLastOrientation={orientation}\n    mRotation={rotation} mDeferredRotationPauseCount=0\n    mUserRotationMode={mode} mUserRotation=ROTATION_0\n"
            );
            std::fs::write(dir.join(format!("read-{}.txt", n + 1)), dump).expect("read");
        }
        let script = format!(
            r#"d="$(dirname "$0")"
case "$*" in
  *"shell dumpsys window displays")
    n=$(( $(cat "$d/reads" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/reads"
    if [ "$n" = 1 ]; then sleep {delay}; fi
    if [ -e "$d/read-$n.txt" ]; then cat "$d/read-$n.txt"; else cat "$d/read-{}.txt"; fi;;
  *) echo 1;;
esac
"#,
            reads.len(),
            delay = delay
        );
        crate::testing::write_script(&dir.join("adb"), &script);
    }

    #[test]
    fn rotate_says_when_the_guest_stayed_upright_and_where_it_turned_to() {
        const LAUNCHER: (&str, &str, i32, u32) = ("com.google.android.apps.nexuslauncher", ".NexusLauncherActivity", 5, 0);
        let f = fixture("rotlauncher");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        fake_dumpsys(&f, LAUNCHER, LAUNCHER);
        let d = f.android.device("phone").expect("phone");
        // A wait long enough that the read before the turn (a third of it) answers on a loaded
        // host; the launcher can't turn, so it returns after one more read anyway.
        let r = d.rotate_within(&f.android, Duration::from_secs(3)).expect("rotate");
        assert_eq!(r.rotation, Some(Rotation::Deg0));
        assert_eq!(
            r.note.as_deref(),
            Some("the guest stayed upright: the app in front (`com.google.android.apps.nexuslauncher`) doesn't rotate")
        );
        assert_eq!(wait_for(&fake.console, 1), ["rotate"]);

        let f = fixture("rotsettings");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        // The guest turns with its top to the right: ROTATION_270, a quarter turn clockwise.
        fake_dumpsys(&f, ("com.android.settings", ".Settings", -1, 0), ("com.android.settings", ".Settings", -1, 3));
        *fake.rotation.lock().expect("rotation") = 90;
        let d = f.android.device("phone").expect("phone");
        let r = d.rotate_within(&f.android, Duration::from_secs(5)).expect("rotate");
        assert_eq!(r, Rotated { rotation: Some(Rotation::Deg90), note: None });
    }

    /// emu turns its frames only once the guest's rotation transition is over (#3056), a few
    /// hundred ms after the guest's window manager reports the turn: `rotate` returns when emu
    /// shows it too, so a screenshot right after it is the new layout, turned.
    #[test]
    fn rotate_returns_once_emu_shows_the_turn() {
        let f = fixture("rotemu");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        fake_dumpsys(&f, ("com.android.settings", ".Settings", -1, 0), ("com.android.settings", ".Settings", -1, 3));
        let turned = fake.rotation.clone();
        let emu = std::thread::spawn(move || {
            sleep(Duration::from_millis(150));
            *turned.lock().expect("rotation") = 90;
        });
        let d = f.android.device("phone").expect("phone");
        let started = Instant::now();
        let r = d.rotate_within(&f.android, Duration::from_secs(8)).expect("rotate");
        assert!(started.elapsed() >= Duration::from_millis(150), "returned before emu turned: {:?}", started.elapsed());
        assert_eq!(r, Rotated { rotation: Some(Rotation::Deg90), note: None });
        emu.join().expect("emu");

        // The stock emulator has no `rotation` to wait for: back at the guest's turn.
        let f = fixture("rotstock");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = crate::testing::fake_stock_emulator(&f.android, "phone");
        fake_dumpsys(&f, ("com.android.settings", ".Settings", -1, 0), ("com.android.settings", ".Settings", -1, 3));
        let d = f.android.device("phone").expect("phone");
        let started = Instant::now();
        let r = d.rotate_within(&f.android, Duration::from_secs(20)).expect("rotate");
        assert_eq!(r, Rotated { rotation: Some(Rotation::Deg90), note: None });
        assert!(started.elapsed() < Duration::from_secs(10), "not the whole wait: {:?}", started.elapsed());
    }

    #[test]
    fn rotate_returns_within_its_wait_when_adbd_hangs() {
        let f = fixture("rothang");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        let dir = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        crate::testing::write_script(&dir.join("adb"), "case \"$*\" in\n  *dumpsys*) exec sleep 30;;\n  *) echo 1;;\nesac\n");
        let d = f.android.device("phone").expect("phone");
        let started = Instant::now();
        let r = d.rotate_within(&f.android, Duration::from_millis(900)).expect("rotate");
        let took = started.elapsed();
        assert!(took < Duration::from_millis(2500), "bounded by the one deadline, took {took:?}");
        assert_eq!(r, Rotated::default(), "nothing could be read");
        assert_eq!(wait_for(&fake.console, 1), ["rotate"], "the turn was still sent");
    }

    #[test]
    fn rotate_returns_at_once_when_the_app_in_front_refuses_it() {
        // A portrait-only app, and auto-rotate off under an app that doesn't ask for the sensor.
        let portrait = ("com.example.portrait", ".Main", 1, 0);
        let settings = ("com.android.settings", ".Settings", -1, 0);
        for (name, locked, app, why) in
            [("rotearly", false, portrait, "doesn't rotate"), ("rotlocked", true, settings, "auto-rotate is off")]
        {
            let f = fixture(name);
            f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
            let _fake = fake_emulator(&f.android, "phone");
            fake_dumpsys_reads(&f, locked, &[app]);
            let d = f.android.device("phone").expect("phone");
            let started = Instant::now();
            let r = d.rotate_within(&f.android, Duration::from_secs(30)).expect("rotate");
            assert!(started.elapsed() < Duration::from_secs(5), "{name}: known from the first read, not after the wait");
            assert_eq!(r.rotation, Some(Rotation::Deg0), "{name}");
            let note = r.note.expect("note");
            assert!(note.contains(why), "{name}: {note}");
        }
    }

    #[test]
    fn rotate_waits_for_a_late_turn_the_app_or_the_sensor_still_makes() {
        // A sensorLandscape app at 90° (ROTATION_270), and a sensor app with auto-rotate off:
        // both follow the sensor, so a turn the second read hasn't seen yet is still caught.
        let landscape = |rotation| ("com.example.game", ".Game", 6, rotation);
        let sensor = |rotation| ("com.example.video", ".Player", 4, rotation);
        for (name, locked, reads, turned) in [
            ("rotsensorland", false, [landscape(3), landscape(3), landscape(1)], Rotation::Deg270),
            ("rotsensorlock", true, [sensor(0), sensor(0), sensor(3)], Rotation::Deg90),
        ] {
            let f = fixture(name);
            f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
            let fake = fake_emulator(&f.android, "phone");
            fake_dumpsys_reads(&f, locked, &reads);
            // emu has shown the turn by the time the guest's window manager reports it.
            *fake.rotation.lock().expect("rotation") = turned.degrees();
            let d = f.android.device("phone").expect("phone");
            let started = Instant::now();
            let r = d.rotate_within(&f.android, Duration::from_secs(10)).expect("rotate");
            assert_eq!(r, Rotated { rotation: Some(turned), note: None }, "{name}");
            assert!(started.elapsed() < Duration::from_secs(8), "{name}: returned at the turn, not after the wait");
        }
    }

    #[test]
    fn rotate_from_upright_says_a_slow_guest_may_only_be_late() {
        let f = fixture("rotslow");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = fake_emulator(&f.android, "phone");
        let settings = ("com.android.settings", ".Settings", -1, 0);
        // The read before the turn takes 0.4 s, so the guest had 2.6 s from the turn, not the 3 s
        // from before that read. The read may take a third of the wait, 1 s here: 0.6 s of room
        // for the fake adb script to start, which a macOS runner needs (0.1 s was not enough, and
        // a read past its limit is no read: the rotate then reports nothing, not a late guest).
        fake_dumpsys_reads_slow_first(&f, false, &[settings, settings], "0.4");
        let d = f.android.device("phone").expect("phone");
        // The guest stays upright: the wait is over once a read after the turn has said so.
        let reads = f.root.join("sdk/platform-tools/reads");
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, move || {
            std::fs::read_to_string(&reads).ok().and_then(|n| n.trim().parse::<u32>().ok()).is_some_and(|n| n >= 2)
        });
        let note = d.rotate_within(&f.android, Duration::from_secs(3)).expect("rotate").note.expect("note");
        let waited: f64 = note
            .split("didn't turn within ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{note}"));
        assert!((1.5..=2.8).contains(&waited), "counted from the turn, after the slow read: {note}");
    }

    /// Adds an installed system image under the fixture's SDK.
    fn add_image(f: &Fixture, dir: &str, image_tag: &str) {
        let d = f.root.join("sdk/system-images").join(dir);
        std::fs::create_dir_all(&d).expect("image dir");
        std::fs::write(d.join("system.img"), b"s").expect("system.img");
        std::fs::write(d.join("source.properties"), format!("AndroidVersion.ApiLevel=34\nSystemImage.TagId={image_tag}\n")).expect("props");
    }

    #[test]
    fn the_eraser_and_barrel_button_need_the_stylus_device() {
        use sim_core::stylus::{PenPhase, PenSample};
        let f = fixture("stylus");
        f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        let d = f.android.device("watch").expect("watch");
        for s in [
            PenSample { button: true, ..PenSample::new(1, 1, PenPhase::Down) },
            PenSample { eraser: true, ..PenSample::new(1, 1, PenPhase::Down) },
        ] {
            let e = d.stylus(&[s], Duration::ZERO).expect_err("no stylus device");
            assert!(e.starts_with("watch has no stylus device") && e.contains("hw.stylus=yes"), "{e}");
        }
        // A plain pen needs none: it gets as far as asking the device.
        let e = d.stylus(&[PenSample::new(1, 1, PenPhase::Down)], Duration::ZERO).expect_err("not running");
        assert!(!e.contains("hw.stylus"), "{e}");
    }

    #[test]
    fn only_devices_with_a_touchpad_take_touchpad_input() {
        let f = fixture("pad");
        add_image(&f, "android-36/ai-glasses/arm64-v8a", "ai-glasses");
        f.android.create("glasses", "system-images;android-36;ai-glasses;arm64-v8a", None).expect("glasses");
        f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        let watch = f.android.device("watch").expect("watch");
        assert!(watch.touchpad(1, 1, "tap").expect_err("no touchpad").starts_with("watch has no touchpad"));
        let glasses = f.android.device("glasses").expect("glasses");
        assert_eq!(glasses.touchpad_swipe((0, 0), (1542, 10), Duration::ZERO), Err("the touchpad is 1542x297".into()));
        assert_eq!(glasses.touchpad(1, 1, "tap"), Err("glasses isn't running; boot it first".into()));
    }

    /// A fake `adb` that counts its runs in `<root>/adb-runs` and answers `1`.
    fn fake_adb(f: &Fixture) -> PathBuf {
        let dir = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        crate::testing::write_script(&dir.join("adb"), &format!("echo run >> {}/adb-runs\necho 1\n", f.root.display()));
        f.root.join("adb-runs")
    }

    /// A fake `adb` that answers simee's balloon driver load with `<root>/balloon-mode`'s marker
    /// (`loaded` also creates `<root>/balloon.loaded`, the fake guest's driver), logging each run
    /// to `<root>/adb-log`.
    fn balloon_adb(f: &Fixture, mode: &str) {
        let dir = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        let root = f.root.display();
        std::fs::write(f.root.join("balloon-mode"), mode).expect("mode");
        let script = format!(
            "echo \"$*\" >> {root}/adb-log\ncase \"$*\" in *@balloon:*) m=$(cat {root}/balloon-mode); \
             [ \"$m\" = loaded ] && touch {root}/balloon.loaded; echo \"@balloon:$m\";; esac\n"
        );
        crate::testing::write_script(&dir.join("adb"), &script);
    }

    #[test]
    fn memory_loads_the_balloon_driver_a_stock_image_leaves_out() {
        let f = fixture("balloonload");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        *fake.balloon_driver.lock().expect("driver") = Some(f.root.join("balloon.loaded"));
        balloon_adb(&f, "loaded");
        let d = f.android.device("phone").expect("running");
        let r = d.memory(&f.android, None).expect("memory");
        assert_eq!(r.balloon, emu_proto::memory::Balloon::Active, "{r:?}");
        assert_eq!(r.guest_total_bytes, Some(crate::testing::FAKE_GUEST_TOTAL), "the driver's statistics");
        let log = std::fs::read_to_string(f.root.join("adb-log")).expect("adb ran");
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("shell ") && log.contains("modprobe -d $d virtio_balloon"), "{log}");
        // Running now: no second load.
        assert_eq!(d.memory(&f.android, Some(256)).expect("target").target_bytes, 256 << 20);
        assert_eq!(std::fs::read_to_string(f.root.join("adb-log")).expect("log").lines().count(), 1);
        let console = fake.console.lock().expect("console").clone();
        assert_eq!(console.first().map(String::as_str), Some("memory"));
        assert_eq!(console.last().map(String::as_str), Some("memory target 256"));
    }

    #[test]
    fn memory_says_no_driver_when_the_guest_cant_load_one() {
        use emu_proto::memory::Balloon;
        let f = fixture("balloonnone");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        *fake.balloon_driver.lock().expect("driver") = Some(f.root.join("balloon.loaded"));
        let d = f.android.device("phone").expect("running");
        for (mode, balloon) in
            [("noroot", Balloon::NoDriver), ("nomodule", Balloon::NoDriver), ("failed", Balloon::NoDriver), ("booting", Balloon::Waiting)]
        {
            balloon_adb(&f, mode);
            let r = d.memory(&f.android, None).expect("memory");
            assert_eq!((r.balloon, r.guest_total_bytes), (balloon, None), "{mode}");
            assert_eq!(r.host_rss_bytes, Some(crate::testing::FAKE_HOST_RSS), "{mode}: the host's side still reads");
        }
        // adb that answers nothing it knows: the console's word stands.
        std::fs::write(f.root.join("balloon-mode"), "").expect("mode");
        assert_eq!(d.memory(&f.android, None).expect("memory").balloon, Balloon::Waiting);
    }

    #[test]
    fn memory_of_a_running_balloon_sets_the_reporting_order_once_per_boot() {
        let f = fixture("balloonup");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = fake_emulator(&f.android, "phone");
        balloon_adb(&f, "bound");
        let d = f.android.device("phone").expect("running");
        for _ in 0..3 {
            assert_eq!(d.memory(&f.android, None).expect("memory").balloon, emu_proto::memory::Balloon::Active);
        }
        let log = std::fs::read_to_string(f.root.join("adb-log")).expect("adb ran for the order");
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("page_reporting_order"), "{log}");
    }

    fn adb_runs(counter: &Path) -> usize {
        std::fs::read_to_string(counter).map(|t| t.lines().count()).unwrap_or(0)
    }

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    #[test]
    fn boot_is_seen_in_the_log_with_one_adb_confirmation() {
        let f = fixture("bootlog");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let runs = fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone"); // the advertisement and console of the "launched" emu
        let t = Instant::now();
        d.boot_with(&f.android, Duration::from_secs(30), sh("sleep 0.5; echo 'emu: boot completed in 0.5s'; sleep 10")).expect("boots");
        let took = t.elapsed();
        println!("detected {:?} after the line", took.saturating_sub(Duration::from_millis(500)));
        assert!(took >= Duration::from_millis(500), "not before the line: {took:?}");
        // Seen from the log, well before the "emulator" exits 10 s after the line; the bound leaves
        // room for a loaded host, where the fake adb's spawn alone can take a second.
        assert!(took < Duration::from_secs(5), "from the log, not the process exit: {took:?}");
        assert_eq!(adb_runs(&runs), 2, "no adb until the line, then one confirmation and one look for an ANR dialog");
    }

    /// A fake `adb` whose window list has System UI's ANR dialog for the first `anr_looks` looks
    /// (`<root>/anr-looks` counts them), none after; anything else answers 1 (`sys.boot_completed`).
    fn anr_adb(f: &Fixture, anr_looks: usize) -> PathBuf {
        let dir = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&dir).expect("platform-tools");
        let (root, anr) = (f.root.display(), "  Window #3 Window{3f59ea2 u0 Application Not Responding: com.android.systemui}:");
        let script = format!(
            "case \"$*\" in *dumpsys*) echo look >> {root}/anr-looks; \
             if [ $(wc -l < {root}/anr-looks) -le {anr_looks} ]; then echo '{anr}'; fi;; \
             *) echo 1;; esac\n"
        );
        crate::testing::write_script(&dir.join("adb"), &script);
        f.root.join("anr-looks")
    }

    #[test]
    fn a_boot_waits_out_a_system_ui_anr_dialog_and_says_so() {
        let f = fixture("bootanr");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let looks = anr_adb(&f, 1);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        TEST_ANR_POLL.set(Some(Duration::from_millis(20)));
        let note = d
            .boot_with(&f.android, Duration::from_secs(30), sh("echo 'emu: boot completed in 0.1s'; sleep 10"))
            .expect("boots once the dialog clears")
            .expect("a note");
        assert!(note.starts_with("System UI ANR after boot: waited it out;"), "{note}");
        assert_eq!(adb_runs(&looks), 2, "one look found it, the next found it gone");
    }

    #[test]
    fn a_boot_whose_anr_dialog_stays_up_fails_saying_the_host_was_starved() {
        let f = fixture("bootanrup");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let looks = anr_adb(&f, 1000);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        // The wait for the dialog is over once a second look has found it still up.
        TEST_ANR_POLL.set(Some(Duration::from_millis(20)));
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, move || adb_runs(&looks) >= 2);
        let e = d.boot_with(&f.android, crate::clock::LIMIT, sh("echo 'emu: boot completed in 0.1s'; sleep 10")).expect_err("still up");
        assert!(e.starts_with("System UI ANR after boot: the host's CPU or disk was too slow for it;"), "{e}");
    }

    #[test]
    fn a_configured_range_bounds_the_ports_and_a_full_one_refuses() {
        let range = emu_avd::parse_ports("5700-5706").expect("range");
        let (first, last) = (*range.start(), *range.end());
        // The fake probe says 5702's console port is in use: it's skipped, the rest go lowest first.
        let free = |p: u16| p != 5702;
        assert_eq!(allocate_ports(2, first, last, &[], &free), Ok(vec![5700, 5704]));
        assert_eq!(allocate_ports(3, first, last, &[], &free), Ok(vec![5700, 5704, 5706]), "5706 is the range's last");
        let e = allocate_ports(4, first, last, &[], &free).expect_err("full");
        assert!(e.starts_with("only 3 free") && e.contains("5700..5706"), "{e}");
        assert!(allocate_ports(1, first, last, &[5700, 5701, 5704, 5705, 5706], &free).is_err(), "nothing left");
    }

    #[test]
    fn an_explicit_port_is_passed_to_emu_as_is() {
        let f = fixture("explicit-port");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let args = |p| d.launch_command(p, false).get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let a = args(Some(5554));
        let at = a.iter().position(|x| x == "-port").expect("-port");
        assert_eq!(a[at + 1], "5554", "an explicit port is never moved into the range");
        assert!(!args(None).iter().any(|x| x == "-port"), "emu picks from the range itself");
    }

    #[test]
    fn ports_are_handed_out_once_around_running_emulators() {
        assert_eq!(allocate_ports(3, 5600, 5682, &[5602, 5603], &|_| true), Ok(vec![5600, 5604, 5606]));
        assert_eq!(allocate_ports(2, 5601, 5682, &[5605], &|p| p != 5603), Ok(vec![5606, 5608]), "odd start rounds up; adb ports count");
        assert_eq!(allocate_ports(2, 5678, 5682, &[], &|_| true), Ok(vec![5678, 5680]));
        assert!(allocate_ports(4, 5678, 5682, &[], &|_| true).expect_err("too few").starts_with("only 3 free"), "5682 is the last");
        assert_eq!(allocate_ports(0, 5600, 5682, &[], &|_| false), Ok(vec![]));
    }

    #[test]
    fn ports_claimed_by_a_starting_emu_are_skipped() {
        // Another simee (a second farm, a bare `emu` from another tool) holds 5600's claim but
        // hasn't bound or advertised yet: only the lock file shows it.
        let locks = f_dir("port-locks");
        std::fs::create_dir_all(&locks).expect("mkdir");
        let held = std::fs::File::create(locks.join("5600.lock")).expect("lock file");
        held.lock().expect("lock");
        std::fs::File::create(locks.join("5602.lock")).expect("an unheld leftover");
        let free = |p: u16| port_usable(Some(&locks), p, |_| true);
        assert!(!free(5600) && free(5602) && free(5601));
        assert_eq!(allocate_ports(2, 5600, 5682, &[], &free), Ok(vec![5602, 5604]));
        drop(held);
        // Released (a child another test forks at this moment holds a copy of the descriptor
        // until it execs, so give it a moment).
        let deadline = Instant::now() + Duration::from_secs(2);
        while emu_avd::port_claimed(&locks, 5600) && Instant::now() < deadline {
            sleep(Duration::from_millis(10));
        }
        assert_eq!(allocate_ports(2, 5600, 5682, &[], &free), Ok(vec![5600, 5602]), "released");
        assert!(!port_usable(None, 5600, |p| p != 5600), "the bind probe still counts");
        let _ = std::fs::remove_dir_all(locks);
    }

    #[test]
    fn a_device_whose_pair_was_taken_moves_to_the_next() {
        let f = fixture("taken");
        let names: Vec<String> = ["t1", "t2"].iter().map(|s| s.to_string()).collect();
        for n in &names {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        fake_adb(&f);
        let _console = fake_emulator(&f.android, "console-only");
        let me = f.android.running_dir.clone().expect("running").join(format!("pid_{}.ini", std::process::id()));
        let console = Running::parse(&format!("pid_{}.ini", std::process::id()), &std::fs::read_to_string(&me).expect("ad"))
            .expect("parse")
            .console_port;
        let run = f.android.running_dir.clone().expect("running");
        let launches = std::sync::Mutex::new(Vec::new());
        let out = f
            .android
            .boot_many_with(
                &names,
                2,
                Duration::from_secs(20),
                5600,
                |_| true,
                |d, port| {
                    launches.lock().expect("launches").push((d.info.udid.clone(), port));
                    // t1's first pair was claimed by someone else between allocation and launch.
                    if port == 5600 {
                        return sh(&format!("echo 'emu: error: console port {port} {}' >&2; exit 1", emu_avd::PORT_TAKEN));
                    }
                    sh(&format!(
                        "printf 'port.serial={console}\\navd.name={}\\nemulator=simee\\n' > {}/pid_$$.ini; \
                     echo 'emu: boot completed in 0.1s'; sleep 2",
                        d.info.udid,
                        run.display()
                    ))
                },
            )
            .expect("boot_many");
        assert_eq!(out.iter().map(|o| (o.avd.as_str(), o.console_port)).collect::<Vec<_>>(), [("t1", 5604), ("t2", 5602)]);
        assert!(out.iter().all(|o| o.result.is_ok()), "{out:?}");
        let tries: Vec<u16> = launches.into_inner().expect("launches").into_iter().filter(|(a, _)| a == "t1").map(|(_, p)| p).collect();
        assert_eq!(tries, [5600, 5604]);
    }

    #[test]
    fn a_timeout_message_carries_the_log_the_notice_and_the_pending_step() {
        let log = "emu: no gfxstream renderer in the SDK; run emu -provision-renderer\nemu: starting vcpus\n\nline3\nline4\nline5\n";
        let m = boot_timeout_message(
            "slow",
            Duration::from_secs(120),
            "; stopped it",
            Path::new("/a/simee/emu.log"),
            log,
            BootStep::Adb,
            false,
        );
        assert!(m.contains("did not finish booting within 120s; stopped it"), "{m}");
        assert!(m.contains("/a/simee/emu.log"), "{m}");
        assert!(m.contains("emu: no gfxstream renderer"), "{m}");
        assert!(m.contains("adb `sys.boot_completed`") && m.contains("line5"), "{m}");
        assert!(!m.contains("--timeout"), "a renderer failure is not a slow boot: {m}");
        let slow = boot_timeout_message("s", Duration::from_secs(60), "", Path::new("l"), "emu: booting\n", BootStep::NoConsole, false);
        assert!(slow.contains("advertise a console") && slow.contains("--timeout 120") && slow.contains("timeout_s: 120"), "{slow}");
    }

    #[test]
    fn software_mode_is_an_x86_64_linux_host_without_usable_kvm() {
        assert!(software_mode_on("linux", "x86_64", || false));
        assert!(!software_mode_on("linux", "x86_64", || true), "KVM runs the guest");
        // Elsewhere the hypervisor is never asked.
        for (os, arch) in [("macos", "aarch64"), ("linux", "aarch64"), ("windows", "x86_64"), ("macos", "x86_64")] {
            assert!(!software_mode_on(os, arch, || panic!("asked KVM on {os} {arch}")), "{os} {arch}");
        }
    }

    /// A project's `accel = "off"` is software mode on a host with KVM (#6174): the wait, the hint and `lower_memory` go by it.
    #[test]
    fn a_pinned_or_flagged_accel_off_asks_for_simees_own_cpu() {
        let dir = sim_core::scratch::Scratch::new("sa-own-cpu");
        let file = |accel: &str| {
            let path = dir.join(format!("{accel}.toml"));
            std::fs::write(&path, format!("[android.host.linux-x86_64]\naccel = \"{accel}\"\n")).expect("write");
            path.to_str().expect("utf8").to_owned()
        };
        let (off, on) = (file("off"), file("on"));
        let asks = |flags: &[&str]| own_cpu_asked(&flags.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>(), |_| None);
        assert!(asks(&["-project-file", &off]) && asks(&["-accel", "off"]) && asks(&["-no-accel"]));
        assert!(!asks(&["-project-file", &on]) && !asks(&[]) && !asks(&["-project-file", "/no/such.toml"]));
        assert!(!asks(&["-accel", "auto", "-project-file", &off]), "a flag wins over the pin");
        let flags = ["-project-file".to_owned(), off.clone()];
        assert!(!own_cpu_asked(&flags, |var| (var == "EMU_X86_CPU").then(|| "kvm".to_owned())), "so does a variable");
        let here = sim_core::host_class::HostClass::HOST == PINNABLE_CPU;
        assert_eq!(software_mode_with(&flags), here || software_mode());
    }

    #[test]
    fn the_default_boot_wait_is_900_s_in_software_mode_only() {
        assert_eq!(default_boot_timeout(true), Duration::from_secs(900));
        assert_eq!(default_boot_timeout(false), BOOT_TIMEOUT);
        assert!(default_boot_timeout(false) < default_boot_timeout(true));
    }

    #[test]
    fn a_software_mode_timeout_hint_names_900() {
        let log = "emu: booting\n";
        let hint =
            |t: u64, software: bool| boot_timeout_message("s", Duration::from_secs(t), "", Path::new("l"), log, BootStep::Adb, software);
        // 120 s doubled is 240, still short of the 454 s a first boot took.
        assert!(hint(120, true).contains("--timeout 900") && hint(120, true).contains("timeout_s: 900"), "{}", hint(120, true));
        assert!(hint(120, false).contains("--timeout 240"), "{}", hint(120, false));
        // A wait past 450 s doubles to more than 900.
        assert!(hint(600, true).contains("--timeout 1200"), "{}", hint(600, true));
    }

    #[test]
    fn the_timeout_reports_only_the_last_probes_adb_error() {
        let mut seen = AdbSeen::default();
        seen.see(Some("error: device offline".into()), false);
        seen.see(Some("adb server version mismatch".into()), true);
        assert_eq!((seen.failure.as_deref(), seen.hard_fails), (Some("adb server version mismatch"), 1));
        seen.see(None, false); // adb recovered; the guest is just not up yet
        assert_eq!((seen.failure, seen.hard_fails), (None, 0));
    }

    #[test]
    fn a_probe_that_never_asked_adb_is_not_waiting() {
        let f = fixture("probe-not-asked");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = fake_emulator(&f.android, "phone");
        let mut r = f.android.running().into_iter().next().expect("running");
        // A simee guest whose console doesn't answer: adb is never run.
        r.simee = true;
        r.console_port = 1;
        let hang = broken_adb(&f, "sleep 30");
        let grace = Duration::from_millis(400);
        assert_eq!(probe_within(&r, Some(&hang), Duration::from_millis(300), grace, false), Probe::NotAsked);
        // The loop leaves what adb last said alone for it.
        let mut seen = AdbSeen::default();
        seen.see(Some("adb server version mismatch".into()), true);
        match probe_within(&r, Some(&hang), Duration::from_millis(300), grace, false) {
            Probe::NotAsked => {}
            _ => seen.see(None, false),
        }
        assert_eq!((seen.failure.as_deref(), seen.hard_fails), (Some("adb server version mismatch"), 1));
    }

    #[test]
    fn a_timeout_after_the_console_is_up_names_adb_not_the_console() {
        let f = fixture("timeout-adb");
        f.android.create("up", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("up").expect("stopped");
        let run = f.root.join("running");
        std::fs::create_dir_all(&run).expect("running dir");
        let script = format!("printf 'port.serial=5600\\navd.name=up\\nemulator=simee\\n' > {}/pid_$$.ini; exec sleep 60", run.display());
        let err = d.boot_with(&f.android, Duration::from_millis(800), sh(&script)).expect_err("never boots");
        assert!(err.contains("adb `sys.boot_completed`"), "{err}");
        assert!(!err.contains("advertise a console"), "{err}");
    }

    #[test]
    fn an_emu_refusing_boot_flags_fails_the_boot_naming_them_and_the_lenient_flag() {
        let f = fixture("refused-boot-flag");
        f.android.create("bad", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("bad").expect("stopped");
        let script = "echo 'warning: x' >&2; echo \"emu: error: refusing stock flags that change what boots, which emu doesn't implement: -kernel /k (pass -simee-lenient-flags to ignore them with a warning)\" >&2; echo 'later' >&2; exit 1";
        let err = d.boot_with(&f.android, Duration::from_secs(30), sh(script)).expect_err("refused");
        assert!(err.contains("before booting:") && err.contains("-kernel /k") && err.contains("-simee-lenient-flags"), "{err}");
    }

    #[test]
    fn an_emu_refusing_a_flag_fails_the_boot_naming_the_flag() {
        let f = fixture("unknown-flag");
        f.android.create("bad", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("bad").expect("stopped");
        let script = "echo 'unknown option: -bogus-flag' >&2; echo 'please use -help for a list of valid options' >&2; exit 1";
        let err = d.boot_with(&f.android, Duration::from_secs(30), sh(script)).expect_err("refused");
        assert!(err.contains("before booting: unknown option: -bogus-flag"), "{err}");
        assert!(!err.contains("before booting: please use -help"), "{err}");
    }

    #[test]
    fn a_boot_that_times_out_stops_and_reaps_its_emulator() {
        let f = fixture("timeout");
        f.android.create("slow", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("slow").expect("stopped");
        let pid_file = f.root.join("slow.pid");
        // An emu that never boots; it quits on SIGINT as emu does.
        let t = Instant::now();
        let err = d
            .boot_with(&f.android, Duration::from_millis(500), sh(&format!("echo $$ > {}; exec sleep 60", pid_file.display())))
            .expect_err("never boots");
        assert!(err.contains("did not finish booting") && err.contains("stopped it"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let pid: i32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("pid");
        // Gone and reaped: a zombie would still answer signal 0.
        let alive = Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().expect("kill -0");
        assert!(!alive.success(), "pid {pid} is still there");
    }

    #[test]
    fn a_canceled_boot_stops_an_emulator_that_never_comes_up_or_leaves_it() {
        // `trap`: one that ignores the ask is killed.
        for (undo, script) in
            [(Undo::Stop, "exec sleep 60"), (Undo::Stop, "trap '' INT; while :; do sleep 0.05; done"), (Undo::Leave, "exec sleep 60")]
        {
            let f = fixture("canceled");
            f.android.create("held", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
            let d = f.android.device("held").expect("stopped");
            let pid_file = f.root.join("held.pid");
            let pid = || std::fs::read_to_string(&pid_file).ok().and_then(|p| p.trim().parse::<i32>().ok());
            let t = Instant::now();
            let err = d
                .boot_launching(
                    &f.android,
                    Duration::from_secs(60),
                    || {
                        sh(&format!(
                            "{}; echo $$ > {}; {script}",
                            if script.starts_with("trap") { "trap '' INT" } else { ":" },
                            pid_file.display()
                        ))
                    },
                    &|| Ok(()),
                    &|| pid().map(|_| undo),
                )
                .expect_err("canceled");
            assert!(t.elapsed() < CANCEL_GRACE + Duration::from_secs(5), "{:?}", t.elapsed());
            let pid = pid().expect("pid").to_string();
            let alive = Command::new("kill").args(["-0", &pid]).stderr(Stdio::null()).status().expect("kill -0").success();
            let said = if undo == Undo::Stop { "was stopped" } else { "runs on" };
            assert!(err.contains(&pid) && err.ends_with(said), "{err}");
            assert_eq!(alive, undo == Undo::Leave, "{err}");
            if alive {
                let _ = Command::new("kill").arg(&pid).status();
            }
        }
    }

    #[test]
    fn an_emulator_that_ignores_sigint_is_killed() {
        let mut child = sh("trap '' INT; while :; do sleep 0.05; done").spawn().expect("spawn");
        sleep(Duration::from_millis(200)); // the trap is set
        let t = Instant::now();
        stop_child(&mut child, Duration::from_millis(300), None).expect("stopped");
        assert!(t.elapsed() >= Duration::from_millis(300), "waited the grace first");
        assert!(child.try_wait().expect("wait").is_some(), "reaped");
    }

    #[test]
    fn launches_stream_logcat_to_the_avd() {
        let f = fixture("logcat-arg");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let args: Vec<String> = d.launch_command(Some(5600), false).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let at = args.iter().position(|a| a == "-logcat-output").expect("-logcat-output");
        assert_eq!(Path::new(&args[at + 1]), emu_avd::state_dir(&d.avd.as_ref().expect("avd").dir).join(LOGCAT_FILE));
        let at = args.iter().position(|a| a == "-logcat").expect("-logcat");
        assert_eq!(args[at + 1], LOGCAT_FILTER);
    }

    /// A server's directory may hold another project's file (#6174): no emulator started here looks for one by itself.
    #[test]
    fn a_launch_reads_no_project_file_of_its_own_accord() {
        let f = fixture("project-lookup");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        for cmd in [d.launch_command(None, false), d.farm_launch_command(5600, &[])] {
            let off = cmd.get_envs().any(|(k, v)| k == sim_core::android_pins::LOOKUP_VAR && v.is_some_and(|v| v == "off"));
            assert!(off && !cmd.get_args().any(|a| a == "-project-file"), "{cmd:?}");
        }
    }

    /// A farm's devices get the on-change sensor feed (no idle wakeups, #2722); a lone boot keeps
    /// stock's every-tick feed.
    #[test]
    fn farm_launches_send_sensors_on_change_and_lone_boots_do_not() {
        let f = fixture("farm-sensors");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let args = |c: Command| -> Vec<String> { c.get_args().map(|a| a.to_string_lossy().into_owned()).collect() };
        let farm = args(d.farm_launch_command(5600, &[]));
        assert!(farm.iter().any(|a| a == "-sensors-on-change"), "{farm:?}");
        assert!(!farm.iter().any(|a| a == BALLOON_FLAG), "the balloon is a farm's choice: {farm:?}");
        let ballooned = args(d.farm_launch_command(5600, &[BALLOON_FLAG]));
        assert_eq!(ballooned.last().map(String::as_str), Some(BALLOON_FLAG), "{ballooned:?}");
        assert!(farm.iter().any(|a| a == "-no-audio"), "a farm stays silent: {farm:?}");
        assert_eq!(farm[farm.iter().position(|a| a == "-port").expect("-port") + 1], "5600");
        for audio in [false, true] {
            assert!(!args(d.launch_command(None, audio)).iter().any(|a| a == "-sensors-on-change"));
        }
    }

    #[test]
    fn launches_pass_the_saved_camera_links() {
        let f = fixture("camera-arg");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let dir = d.avd.as_ref().expect("avd").dir.clone();
        let args =
            |d: &Device| -> Vec<String> { d.launch_command(None, false).get_args().map(|a| a.to_string_lossy().into_owned()).collect() };
        assert!(!args(&d).iter().any(|a| a.starts_with("-camera")), "nothing saved, nothing passed");
        save_cameras(&dir, &[("front".into(), "solid:orange".into()), ("back".into(), "qr:hello world".into())]).expect("save");
        let saved = [("back".to_owned(), "qr:hello world".to_owned()), ("front".to_owned(), "solid:orange".to_owned())];
        assert_eq!(saved_cameras(&dir), saved);
        let a = args(&d);
        let at = a.iter().position(|x| x == "-camera-back").expect("-camera-back");
        assert_eq!(a[at + 1], "qr:hello world");
        let at = a.iter().position(|x| x == "-camera-front").expect("-camera-front");
        assert_eq!(a[at + 1], "solid:orange");
        // Another device's screen is saved as it was linked, and emu gets the feed the server
        // serves it on.
        save_cameras(&dir, &[("back".into(), "device:tablet:0,0,540,960".into())]).expect("save");
        assert_eq!(saved_cameras(&dir), [("back".to_owned(), "device:tablet:0,0,540,960".to_owned())]);
        let a = args(&d);
        let at = a.iter().position(|x| x == "-camera-back").expect("-camera-back");
        let feed = camera_feed_socket(&dir, "back");
        assert_eq!(a[at + 1], format!("feed:{}", feed.display()));
        assert_eq!(feed, emu_avd::state_dir(&dir).join("cam-back.sock"), "a short AVD path: in its state directory");
        assert_ne!(camera_feed_socket(&dir, "front"), feed);
        save_cameras(&dir, &[("back".into(), "qr:hello world".into()), ("front".into(), "solid:orange".into())]).expect("save");
        assert!(save_cameras(&dir, &[("side".into(), "qr:x".into())]).is_err());
        assert!(save_cameras(&dir, &[("back".into(), "qr:a\nfront=x".into())]).is_err(), "one line per link");
        assert_eq!(saved_cameras(&dir), saved, "a refused save keeps what was there");
        save_cameras(&dir, &[]).expect("clear");
        assert!(saved_cameras(&dir).is_empty() && !emu_avd::state_dir(&dir).join(CAMERAS_FILE).exists());
    }

    #[test]
    fn a_bad_cameras_ini_line_is_skipped_with_a_warning_and_the_boot_goes_on() {
        let f = fixture("camera-bad-line");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let dir = d.avd.as_ref().expect("avd").dir.clone();
        let state = emu_avd::state_dir(&dir);
        std::fs::create_dir_all(&state).expect("state dir");
        std::fs::write(state.join(CAMERAS_FILE), "back=foo:bar\n# a comment\nfront=qr:hello\nside=qr:x\nnonsense\n").expect("write");
        assert_eq!(saved_cameras(&dir), [("front".to_owned(), "qr:hello".to_owned())], "only the valid link");
        let warnings = saved_cameras_warnings(&dir);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(warnings[0].contains(CAMERAS_FILE) && warnings[0].contains("line 1") && warnings[0].contains("foo:bar"), "{warnings:?}");
        assert!(warnings[1].contains("line 4") && warnings[2].contains("line 5"), "{warnings:?}");
        let args: Vec<String> = d.launch_command(None, false).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(!args.iter().any(|a| a == "-camera-back"), "the bad link isn't passed to emu");
        let at = args.iter().position(|a| a == "-camera-front").expect("-camera-front");
        assert_eq!(args[at + 1], "qr:hello");
        // Every kind of source emu takes stays valid.
        for ok in [
            "none",
            "emulated",
            "virtualscene",
            "webcam0",
            "webcam:OBS-1",
            "pattern:testcard",
            "text:a b",
            "image:/x.png",
            "solid:red",
            "device:A",
        ] {
            std::fs::write(state.join(CAMERAS_FILE), format!("back={ok}\n")).expect("write");
            assert!(saved_cameras_warnings(&dir).is_empty(), "{ok}");
            assert_eq!(saved_cameras(&dir).len(), 1, "{ok}");
        }
    }

    #[test]
    fn concurrent_saves_neither_collide_nor_lose_an_update() {
        let f = fixture("camera-concurrent");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let dir = f.android.device("phone").expect("device").avd.as_ref().expect("avd").dir.clone();
        for round in 0..20 {
            save_cameras(&dir, &[]).expect("clear");
            let threads: Vec<_> = ["back", "front"]
                .into_iter()
                .map(|facing| {
                    let dir = dir.clone();
                    std::thread::spawn(move || {
                        update_cameras(&dir, |links| {
                            links.retain(|(f, _)| f != facing);
                            links.push((facing.to_owned(), format!("qr:{facing}")));
                        })
                    })
                })
                .collect();
            for t in threads {
                t.join().expect("thread").unwrap_or_else(|e| panic!("round {round}: {e}"));
            }
            assert_eq!(
                saved_cameras(&dir),
                [("back".to_owned(), "qr:back".to_owned()), ("front".to_owned(), "qr:front".to_owned())],
                "round {round}: both updates kept"
            );
        }
        // Plain saves from many threads at once never fail on a shared temporary file.
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || save_cameras(&dir, &[("back".into(), format!("qr:{i}"))]))
            })
            .collect();
        for t in threads {
            t.join().expect("thread").expect("save");
        }
        let state = emu_avd::state_dir(&dir);
        let leftovers: Vec<_> = std::fs::read_dir(&state).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert!(!leftovers.iter().any(|n| n.to_string_lossy().ends_with(".tmp")), "{leftovers:?}");
    }

    #[test]
    fn launches_are_silent_unless_audio_is_asked_for() {
        let f = fixture("audio-arg");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let d = f.android.device("phone").expect("device");
        let silent = |audio| d.launch_command(None, audio).get_args().any(|a| a == "-no-audio");
        assert!(silent(false), "tools and farms: no host audio stream per device");
        assert!(!silent(true), "a person watching hears it");
        // The gRPC service is opt-in (SIMEE_EMU_GRPC, inherited): no launch grabs a port for it.
        for audio in [false, true] {
            assert!(!d.launch_command(None, audio).get_args().any(|a| a == "-grpc"), "no -grpc unless asked");
        }
    }

    #[test]
    fn the_device_log_is_the_consoles_critical_lines_then_logcat() {
        let dir = f_dir("devlog");
        std::fs::create_dir_all(emu_avd::state_dir(&dir)).expect("mkdir");
        assert!(device_log_tail(&dir, 200).is_empty());
        std::fs::write(emu_avd::state_dir(&dir).join("console.log"), "").expect("quiet console");
        std::fs::write(emu_avd::state_dir(&dir).join("logcat.txt.1"), "o1\no2\no3\n").expect("rolled over");
        std::fs::write(emu_avd::state_dir(&dir).join("logcat.txt"), "l1\nl2\n").expect("logcat");
        assert_eq!(device_log_tail(&dir, 4), ["o2", "o3", "l1", "l2"], "the rolled-over file fills a short current one");
        assert_eq!(logcat_tail(&dir, 2), ["l1", "l2"]);
        std::fs::write(emu_avd::state_dir(&dir).join("console.log"), "Kernel panic - not syncing\n").expect("panic");
        assert_eq!(device_log_tail(&dir, 4), ["Kernel panic - not syncing", "o3", "l1", "l2"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boot_many_runs_k_at_a_time_on_their_own_ports() {
        let f = fixture("many");
        let names: Vec<String> = ["d1", "d2", "d3", "bad"].iter().map(|s| s.to_string()).collect();
        for n in &names {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        fake_adb(&f);
        // One fake console answers for every device; each launched "emu" advertises itself
        // (its shell's PID) with it, then prints the boot line.
        let _console = fake_emulator(&f.android, "console-only");
        let me = f.android.running_dir.clone().expect("running").join(format!("pid_{}.ini", std::process::id()));
        let ad = std::fs::read_to_string(&me).expect("fake ad");
        let console = Running::parse(&format!("pid_{}.ini", std::process::id()), &ad).expect("parse").console_port;
        let run = f.android.running_dir.clone().expect("running");
        let launches = std::sync::Mutex::new(Vec::new());
        let t = Instant::now();
        let out = f
            .android
            .boot_many_with(
                &names,
                2,
                Duration::from_secs(20),
                5600,
                |_| true,
                |d, port| {
                    launches.lock().expect("launches").push((d.info.udid.clone(), port));
                    if d.info.udid == "bad" {
                        return sh("echo 'emu: error: no hypervisor' >&2; exit 1");
                    }
                    sh(&format!(
                        "printf 'port.serial={console}\\navd.name={}\\nemulator=simee\\n' > {}/pid_$$.ini; sleep 0.4; \
                     echo 'emu: boot completed in 0.4s'; sleep 3",
                        d.info.udid,
                        run.display()
                    ))
                },
            )
            .expect("boot_many");
        let took = t.elapsed();
        assert_eq!(
            out.iter().map(|o| (o.avd.as_str(), o.console_port)).collect::<Vec<_>>(),
            [("d1", 5600), ("d2", 5602), ("d3", 5604), ("bad", 5606)]
        );
        assert!(out[..3].iter().all(|o| o.result.as_ref().is_ok_and(|d| *d >= Duration::from_millis(400))), "{out:?}");
        assert!(out[3].result.as_ref().expect_err("bad fails").contains("no hypervisor"), "{out:?}");
        assert!(took >= Duration::from_millis(800), "three 0.4 s boots two at a time take two rounds: {took:?}");
        let mut ports: Vec<u16> = launches.into_inner().expect("launches").into_iter().map(|(_, p)| p).collect();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 4, "one port each");
        assert!(f.android.boot_many(&["nope".to_string()], 1, Duration::from_secs(1), 5600).is_err(), "unknown AVDs fail up front");
    }

    /// Records when each AVD started and finished; after `stop_after` have finished it starts no more.
    struct Watch {
        t0: Instant,
        stop_after: usize,
        started: std::sync::Mutex<Vec<(usize, Duration)>>,
        launched: std::sync::Mutex<Vec<usize>>,
        finished: std::sync::Mutex<Vec<(usize, Duration, bool)>>,
        /// Whether `slow` (0) had finished when f3 (3) started, once it has.
        slow_done_at_f3: std::sync::Mutex<Option<bool>>,
        /// A file written as f3 starts; set only when `slow` waits for it.
        f3_flag: std::sync::OnceLock<std::path::PathBuf>,
    }

    impl BootHook for Watch {
        fn start(&self, i: usize) -> Result<(), String> {
            if self.finished.lock().expect("finished").len() >= self.stop_after {
                return Err("not started: stopped".into());
            }
            self.started.lock().expect("started").push((i, self.t0.elapsed()));
            if i == 3 {
                let slow_done = self.finished.lock().expect("finished").iter().any(|f| f.0 == 0);
                *self.slow_done_at_f3.lock().expect("slow_done_at_f3") = Some(slow_done);
                if let Some(flag) = self.f3_flag.get() {
                    std::fs::write(flag, "").map_err(|e| format!("flag: {e}"))?;
                }
            }
            Ok(())
        }

        fn launching(&self, i: usize) -> Result<(), String> {
            self.launched.lock().expect("launched").push(i);
            Ok(())
        }

        fn finished(&self, i: usize, outcome: &BootOutcome) {
            self.finished.lock().expect("finished").push((i, self.t0.elapsed(), outcome.result.is_ok()));
        }
    }

    /// `slow`, `f1`, `f2` and `f3` booted two at a time by a fresh fixture `tag` with `hook`:
    /// `slow` takes 0.45 s, the others 0.08 s each. With `slow_waits_for_f3`, `slow` instead
    /// prints its boot line only once f3 has started (or after 15 s), so no timing decides it.
    fn boot_hooked(tag: &str, hook: &Watch, slow_waits_for_f3: bool) -> Vec<BootOutcome> {
        let f = fixture(tag);
        let names: Vec<String> = ["slow", "f1", "f2", "f3"].iter().map(|s| s.to_string()).collect();
        for n in &names {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        fake_adb(&f);
        let _console = fake_emulator(&f.android, "console-only");
        let me = f.android.running_dir.clone().expect("running").join(format!("pid_{}.ini", std::process::id()));
        let ad = std::fs::read_to_string(&me).expect("fake ad");
        let console = Running::parse(&format!("pid_{}.ini", std::process::id()), &ad).expect("parse").console_port;
        let run = f.android.running_dir.clone().expect("running");
        // Each fake advertises itself only as it prints its boot line. The four share one console
        // and the fake adb says every device booted, so an advertisement up during the boot let
        // adb's fallback (a second in) take `slow` as booted 0.5 s early: on a loaded runner that
        // came before f3 started (#795).
        let flag = f.root.join("f3_started");
        if slow_waits_for_f3 {
            hook.f3_flag.set(flag.clone()).expect("flag set once");
        }
        let launch = |d: &Device, _port: u16| {
            let took = if d.info.udid == "slow" { 0.45 } else { 0.08 };
            let wait = if slow_waits_for_f3 && d.info.udid == "slow" {
                format!("n=0; while [ ! -e {} ] && [ $n -lt 300 ]; do sleep 0.05; n=$((n+1)); done", flag.display())
            } else {
                format!("sleep {took}")
            };
            sh(&format!(
                "{wait}; printf 'port.serial={console}\\navd.name={}\\nemulator=simee\\n' > {}/pid_$$.ini; \
                 echo 'emu: boot completed in {took}s'; sleep 3",
                d.info.udid,
                run.display()
            ))
        };
        f.android.boot_window(&names, 2, Duration::from_secs(20), 5600, |_| true, launch, hook).expect("boot_many")
    }

    fn watch(stop_after: usize) -> Watch {
        Watch {
            t0: Instant::now(),
            stop_after,
            started: Default::default(),
            launched: Default::default(),
            finished: Default::default(),
            slow_done_at_f3: Default::default(),
            f3_flag: Default::default(),
        }
    }

    #[test]
    fn a_hooked_boot_many_refills_its_window_as_each_device_finishes() {
        let all = watch(usize::MAX);
        let out = boot_hooked("hooked", &all, true);
        assert!(out.iter().all(|o| o.result.is_ok()), "{out:?}");
        let started = all.started.into_inner().expect("started");
        let finished = all.finished.into_inner().expect("finished");
        // `slow` prints its boot line only once f3 has started, so f3 starts while `slow` is still
        // booting exactly when f1, f2 and f3 boot one after another beside it, not after it. The
        // check is by event order, not two clock readings.
        assert_eq!(
            *all.slow_done_at_f3.lock().expect("slow_done_at_f3"),
            Some(false),
            "f3 started after slow finished: {started:?} {finished:?}"
        );
        // Every device finished. Which one finishes last depends on the fake's polling, not the
        // window (a loaded CI runner finished `slow` before f3), so the order isn't asserted.
        assert_eq!(finished.len(), 4, "{finished:?}");
    }

    #[test]
    fn a_hooked_boot_many_waits_on_an_avd_another_caller_started_without_launching_it() {
        // `a` and `b` are stopped when the window reads them; while `a` boots, another caller
        // starts `b` (its advertisement, with a live pid). On `b`'s turn the window waits on that
        // emulator: it launches none and doesn't ask `launching`, so `b` is never the caller's.
        let f = fixture("hookedtaken");
        let names: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        for n in &names {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        fake_adb(&f);
        let _console = fake_emulator(&f.android, "console-only");
        let me = f.android.running_dir.clone().expect("running").join(format!("pid_{}.ini", std::process::id()));
        let ad = std::fs::read_to_string(&me).expect("fake ad");
        let console = Running::parse(&format!("pid_{}.ini", std::process::id()), &ad).expect("parse").console_port;
        let run = f.android.running_dir.clone().expect("running");
        let launches = std::sync::Mutex::new(Vec::new());
        let launch = |d: &Device, _port: u16| {
            launches.lock().expect("launches").push(d.info.udid.clone());
            sh(&format!(
                "printf 'port.serial={console}\\navd.name={avd}\\nemulator=simee\\n' > {run}/pid_$$.ini; \
                 sleep 2 & printf 'port.serial={console}\\navd.name=b\\nemulator=simee\\n' > {run}/pid_$!.ini; \
                 sleep 0.2; echo 'emu: boot completed in 0.2s'; sleep 2",
                avd = d.info.udid,
                run = run.display()
            ))
        };
        let hook = watch(usize::MAX);
        let out = f.android.boot_window(&names, 1, Duration::from_secs(20), 5600, |_| true, launch, &hook).expect("boot_many");
        assert!(out.iter().all(|o| o.result.is_ok()), "{out:?}");
        assert_eq!(*launches.lock().expect("launches"), ["a"], "no emulator launched for b");
        assert_eq!(*hook.launched.lock().expect("launched"), [0], "only a is the caller's");
        assert_eq!(out[1].console_port, console, "b's port is the one its emulator advertises");
    }

    #[test]
    fn a_hooked_boot_many_starts_no_more_once_told_to_stop() {
        // Stopped once one has finished: f1 is done, `slow` (in flight) finishes, f2 and f3 never start.
        let one = watch(1);
        let out = boot_hooked("hookstop", &one, false);
        let mut started: Vec<usize> = one.started.into_inner().expect("started").iter().map(|s| s.0).collect();
        started.sort_unstable();
        assert_eq!(started, [0, 1]);
        assert!(out[..2].iter().all(|o| o.result.is_ok()), "{out:?}");
        assert!(out[2..].iter().all(|o| o.result == Err("not started: stopped".into())), "{out:?}");
        assert_eq!(one.finished.into_inner().expect("finished").len(), 2, "only the two started are told they finished");
    }

    #[test]
    fn an_emu_that_dies_fails_the_boot_at_once() {
        let f = fixture("bootdies");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let runs = fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let t = Instant::now();
        let err = d.boot_with(&f.android, Duration::from_secs(60), sh("echo 'no hypervisor' >&2; exit 3")).expect_err("dies");
        assert!(err.starts_with("emu exited") && err.contains("no hypervisor"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(5), "not the 60 s timeout");
        assert_eq!(adb_runs(&runs), 0);
    }

    /// An emulator this process booted is reaped once it exits (#1462): a zombie of a long-lived
    /// caller answers signal 0, and a shutdown waited out its whole limit for it.
    #[test]
    fn a_booted_emulator_is_reaped_when_it_exits() {
        let f = fixture("reaped");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        let pid_file = f.root.join("phone.pid");
        let script = format!("echo $$ > {}; echo 'emu: boot completed in 0.1s'; sleep 0.3", pid_file.display());
        d.boot_with(&f.android, Duration::from_secs(30), sh(&script)).expect("boots");
        let pid: i32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("pid");
        let start = Instant::now();
        let gone = loop {
            let alive = Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().expect("kill -0");
            if !alive.success() {
                break true;
            }
            if start.elapsed() > Duration::from_secs(10) {
                break false;
            }
            sleep(Duration::from_millis(25));
        };
        assert!(gone, "pid {pid} exited but was never reaped");
    }

    /// #2469: an emulator that exits on its own after its boot is an incident with its exit code and
    /// log, once.
    #[test]
    fn a_booted_emulator_that_exits_by_itself_is_an_incident() {
        let mut f = fixture("lost");
        f.android.incident_dir = Some(f.root.join("incidents"));
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        let script = "echo 'emu: boot completed in 0.1s'; sleep 0.3; echo 'emu: host is out of memory'; exit 3";
        d.boot_with(&f.android, Duration::from_secs(30), sh(script)).expect("boots");
        let store = f.android.incidents().expect("a directory");
        let start = Instant::now();
        let all = loop {
            let all = store.list(Some("phone"), None).expect("list");
            if !all.is_empty() || start.elapsed() > Duration::from_secs(10) {
                break all;
            }
            sleep(Duration::from_millis(25));
        };
        let [lost] = all.as_slice() else { panic!("one incident: {all:?}") };
        assert_eq!(lost.detection, sim_core::broker::incident::Detection::WatchedProcessExit);
        assert_eq!(lost.process_exit.as_ref().and_then(|e| e.code), Some(3));
        assert!(lost.output_tail.as_deref().is_some_and(|t| t.ends_with("emu: host is out of memory")), "{lost:?}");
        f.android.sweep_lost([&d]);
        assert_eq!(store.list(Some("phone"), None).expect("list").len(), 1, "a listing finds nothing left to report");
    }

    /// #1553: the launcher makes `<avd>/simee` before emu does (for `emu.log`): the user's alone,
    /// a 0755 one left from before tightened, and the log 0600 even over an old 0644 one.
    #[test]
    fn a_launch_keeps_the_state_dir_and_its_log_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let f = fixture("private");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let dir = emu_avd::state_dir(&d.avd().expect("avd").dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("widen");
        std::fs::write(dir.join("emu.log"), "old").expect("old log");
        std::fs::set_permissions(dir.join("emu.log"), std::fs::Permissions::from_mode(0o644)).expect("widen log");
        let _fake = fake_emulator(&f.android, "phone");
        d.boot_with(&f.android, Duration::from_secs(30), sh("echo 'emu: boot completed in 0.1s'; sleep 0.3")).expect("boots");
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("emu.log"))), (0o700, 0o600));
    }

    #[test]
    fn an_emu_that_never_prints_boot_is_found_by_adb() {
        let f = fixture("bootadb");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let runs = fake_adb(&f);
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        TEST_ADB_FALLBACK.set(Some(Duration::from_millis(20)));
        d.boot_with(&f.android, Duration::from_secs(30), sh("echo started; sleep 3")).expect("boots by adb");
        assert!(adb_runs(&runs) >= 1);
    }

    /// Replaces the SDK's fake adb with a script that runs `body`.
    fn broken_adb(f: &Fixture, body: &str) -> PathBuf {
        let _ = fake_adb(f);
        let adb = f.android.adb().expect("sdk adb");
        crate::testing::write_script(&adb, body);
        adb
    }

    #[test]
    fn a_boot_through_an_adb_of_another_version_is_judged_by_the_console() {
        let f = fixture("bootmismatch");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let asked = f.root.join("asked");
        broken_adb(
            &f,
            &format!(
                "echo \"$*\" >> {}; echo \"adb server version (41) doesn't match this client (40); killing...\" >&2; exit 1",
                asked.display()
            ),
        );
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        TEST_ADB_FALLBACK.set(Some(Duration::from_millis(20)));
        d.boot_with(&f.android, Duration::from_secs(30), sh("echo started; sleep 0.5; echo 'emu: boot completed in 1 s'; sleep 20"))
            .expect("the log line and the console say it is up");
        assert_eq!(adb_runs(&asked), 3, "adb is asked until it has failed hard three times in a row, then not again");
    }

    /// #3928: the display's frame count is not boot (the boot animation presents frames), so with
    /// adb hung or missing only emu's own `boot completed` line lets the console stand in.
    #[test]
    fn without_adb_frames_alone_are_not_booted() {
        let f = fixture("probe-no-adb");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = fake_emulator(&f.android, "phone");
        let mut r = f.android.running().into_iter().next().expect("running");
        r.simee = true;
        assert_eq!(probe(&r, None, ADB_PROBE_LIMIT, false), Probe::NotAsked, "frames > 0 and no log line");
        assert_eq!(probe(&r, None, ADB_PROBE_LIMIT, true), Probe::Booted, "the log line and a console that answers");
        let hang = broken_adb(&f, "sleep 30");
        let p = probe(&r, Some(&hang), Duration::from_millis(300), false);
        assert!(matches!(p, Probe::AdbFailed { hard: true, .. }), "a hung adb is a failure, not a boot: {p:?}");
    }

    /// #5618: SIGKILL ends an emulator, and its PID outlives it for a moment. A boot that finds it
    /// then launches one of its own once it is gone, instead of waiting for it to the time limit.
    #[test]
    fn a_boot_that_finds_a_dying_emulator_launches_its_own() {
        let f = fixture("dying");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let run = f.root.join("running");
        std::fs::create_dir_all(&run).expect("running dir");
        let mut dying = sh("exec sleep 60").spawn().expect("the emulator that ends");
        // Advertised, with no console that answers.
        let ad = "port.serial=5600\navd.name=phone\nemulator=simee\n";
        std::fs::write(run.join(format!("pid_{}.ini", dying.id())), ad).expect("advertisement");
        let d = f.android.device("phone").expect("running");
        assert!(d.running.is_some());
        let end = std::thread::spawn(move || {
            sleep(Duration::from_millis(300));
            dying.kill().expect("kill");
            dying.wait().expect("reaped");
        });
        let launched = f.root.join("launched");
        let err = d
            .boot_with(&f.android, Duration::from_secs(60), sh(&format!("echo x > {}; echo gone; exit 3", launched.display())))
            .expect_err("this stand-in exits");
        end.join().expect("ended");
        assert!(launched.is_file(), "{err}");
        assert!(err.contains("emu exited"), "the launched one's end, not the time limit: {err}");
    }

    /// One that had answered and then ends fails the boot at once: whoever stopped it meant to.
    #[test]
    fn a_boot_whose_running_emulator_stops_says_so_and_launches_none() {
        let f = fixture("stopped-under");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let asked = f.root.join("asked");
        broken_adb(&f, &format!("echo x >> {}; echo 0", asked.display()));
        let _fake = crate::testing::fake_exiting_emulator(&f.android, "phone");
        let d = f.android.device("phone").expect("running");
        let port = d.running.as_ref().expect("running").console_port;
        let end = std::thread::spawn(move || {
            while adb_runs(&asked) == 0 {
                sleep(Duration::from_millis(20));
            }
            sleep(Duration::from_millis(200));
            let _ = console::send(port, &["kill".into()]);
        });
        let launched = f.root.join("launched");
        let err =
            d.boot_with(&f.android, Duration::from_secs(60), sh(&format!("echo x > {}", launched.display()))).expect_err("it stopped");
        end.join().expect("ended");
        assert!(err.contains("stopped before it finished booting"), "{err}");
        assert!(!launched.exists(), "none launched");
    }

    /// #3928: an `emu.log` left by an earlier run, with its `boot completed` line, says nothing of
    /// the instance running now (the stock emulator on the same AVD): with no adb it isn't booted.
    #[test]
    fn a_stale_emu_log_does_not_say_a_running_instance_booted() {
        let f = fixture("stale-log");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let d = f.android.device("phone").expect("stopped");
        let log_dir = emu_avd::state_dir(&d.avd().expect("avd").dir);
        std::fs::create_dir_all(&log_dir).expect("state dir");
        let log = log_dir.join("emu.log");
        std::fs::write(&log, "emu: boot completed in 9 s\n").expect("stale log");
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&log).expect("open").set_modified(old).expect("age it");
        let _fake = fake_stock_emulator(&f.android, "phone");
        let r = f.android.running().into_iter().next().expect("running");
        let ad = f.android.running_dir.clone().expect("running dir").join(format!("pid_{}.ini", r.pid));
        assert!(!log_is_of_run(&log, &ad), "older than the advertisement");
        assert!(!r.simee);
        let d = f.android.device("booted").expect("running");
        let err = d.boot_with(&f.android, Duration::from_millis(600), sh("exit 0")).expect_err("a stale line is no boot");
        assert!(!err.is_empty());
        std::fs::File::options()
            .write(true)
            .open(&log)
            .expect("open")
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .expect("touch");
        assert!(log_is_of_run(&log, &ad), "written after the advertisement");
    }

    /// #3928: three hard adb failures switch to the console, which must not report `booted` while
    /// the log hasn't said so, however many frames the guest presents.
    #[test]
    fn a_failing_adb_cannot_make_an_early_boot() {
        let f = fixture("boot-adb-hung");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let asked = f.root.join("asked");
        broken_adb(
            &f,
            &format!(
                "case \"$1\" in version) echo 'Android Debug Bridge version 1.0.41';; *) echo x >> {}; echo 'error: timed out' >&2; exit 1;; esac",
                asked.display()
            ),
        );
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        TEST_ADB_FALLBACK.set(Some(Duration::from_millis(20)));
        // Well past the third failure, the console has taken over and frames > 0: still waiting.
        let begun = Instant::now();
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, move || {
            adb_runs(&asked) >= ADB_HARD_FAILS as usize && begun.elapsed() > Duration::from_secs(1)
        });
        let err = d.boot_with(&f.android, crate::clock::LIMIT, sh("echo started; exec sleep 20")).expect_err("no line, no boot");
        assert!(err.contains("did not finish booting"), "{err}");
    }

    #[test]
    fn a_boot_that_times_out_names_what_adb_said() {
        let f = fixture("bootunauth");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let asked = f.root.join("asked");
        broken_adb(
            &f,
            &format!(
                "case \"$1\" in version) echo 'Android Debug Bridge version 1.0.41';; *) echo x >> {}; echo 'error: device unauthorized.' >&2; exit 1;; esac",
                asked.display()
            ),
        );
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        // The boot's timeout passes once adb has been asked, and has failed, twice.
        TEST_ADB_FALLBACK.set(Some(Duration::from_millis(20)));
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, move || adb_runs(&asked) >= 2);
        let err = d.boot_with(&f.android, crate::clock::LIMIT, sh("echo started; exec sleep 20")).expect_err("never boots");
        assert!(err.contains("did not finish booting"), "{err}");
        assert!(err.contains("error: device unauthorized.") && err.contains("1.0.41") && err.contains("#2278"), "{err}");
    }

    #[test]
    fn an_adb_probe_has_a_time_limit_and_keeps_stderr() {
        let f = fixture("probe");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let _fake = fake_emulator(&f.android, "phone");
        let r = f.android.running().into_iter().next().expect("running");
        let hang = broken_adb(&f, "sleep 30");
        let t = Instant::now();
        let p = probe(&r, Some(&hang), Duration::from_millis(300), false);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert!(matches!(&p, Probe::AdbFailed { line, hard: true } if line.contains("timed out")), "{p:?}");
        let mismatch = broken_adb(&f, "echo \"adb server version (41) doesn't match this client (40); killing...\" >&2; exit 1");
        assert!(matches!(probe(&r, Some(&mismatch), ADB_PROBE_LIMIT, false), Probe::AdbFailed { hard: true, .. }));
        let unauth = broken_adb(&f, "echo 'error: device unauthorized.' >&2; exit 1");
        assert!(matches!(probe(&r, Some(&unauth), ADB_PROBE_LIMIT, false), Probe::AdbFailed { hard: false, .. }));
        let up = broken_adb(&f, "echo 1");
        assert_eq!(probe(&r, Some(&up), ADB_PROBE_LIMIT, false), Probe::Booted);
        let booting = broken_adb(&f, "echo");
        assert_eq!(probe(&r, Some(&booting), ADB_PROBE_LIMIT, false), Probe::Waiting);
    }

    #[test]
    fn a_boot_whose_adb_hangs_after_the_log_says_booted_still_returns() {
        let f = fixture("bootanrhang");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        // adb answers the boot probe, then hangs on everything after (the ANR look included).
        let marker = f.root.join("asked-once");
        broken_adb(&f, &format!("if [ -e {m} ]; then sleep 60; fi; touch {m}; echo 1", m = marker.display()));
        let d = f.android.device("phone").expect("stopped");
        let _fake = fake_emulator(&f.android, "phone");
        // The look at the dialog is the call that hangs; it gives up after its limit, not 5 s.
        TEST_ANR_LIMIT.set(Some(Duration::from_millis(500)));
        let t = Instant::now();
        d.boot_with(&f.android, Duration::from_secs(30), sh("echo 'emu: boot completed in 0.1s'; sleep 20")).expect("boots");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    }

    #[test]
    fn adb_errors_come_with_their_fix() {
        assert!(adb_fix("adb server version (41) doesn't match this client (40)").contains("adb kill-server"));
        assert!(adb_fix("error: device unauthorized.").contains("#2278"));
        assert!(adb_fix("adb timed out").contains("ANDROID_ADB_SERVER_PORT"));
        assert!(adb_error_is_hard("cannot connect to daemon at tcp:5037"));
        assert!(!adb_error_is_hard("error: device offline"));
        assert!(!adb_error_is_hard("adb: device 'emulator-5554' not found"));
    }

    #[test]
    fn log_tail_reads_appended_lines_once_complete() {
        use std::io::Write;
        let dir = f_dir("tail-line");
        let path = dir.join("emu.log");
        std::fs::write(&path, "starting\n").expect("write");
        let mut tail = LogTail::new(&path);
        assert!(!tail.saw_boot());
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
        file.write_all(b"emu: boot comp").expect("write");
        assert!(!tail.saw_boot(), "a partial line isn't the line");
        file.write_all(b"leted in 9.1s\nmore\n").expect("write");
        assert!(tail.saw_boot());
        assert!(!tail.saw_boot(), "seen lines aren't read again");
        std::fs::write(&path, "gfxstream: emu: boot completed in 15.5s\n").expect("log");
        assert!(LogTail::new(&path).saw_boot(), "half a line of the renderer's came first");
        std::fs::remove_dir_all(dir).ok();
    }

    fn f_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from("/tmp").join(format!("sa-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn booted_resolves_by_what_is_running() {
        let f = fixture("booted");
        for n in ["a", "b", "c"] {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        assert!(f.android.device("booted").is_err(), "nothing is running");
        let _fake = fake_emulator(&f.android, "b");
        let d = f.android.device("booted").expect("b is the booted one");
        assert_eq!((d.info.udid.as_str(), d.info.state, d.avd.is_some()), ("b", DeviceState::Booted, true));
        assert_eq!(f.android.device("c").map(|d| d.info.state), Ok(DeviceState::Shutdown));
        assert!(f.android.device("nope").is_err());
    }

    #[test]
    fn only_foldables_ask_for_their_hinge_before_a_touch() {
        let f = fixture("phonepts");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        // Even an emulator that would say "folded" isn't asked about a phone.
        *fake.fold_status.lock().expect("status") =
            Some("angle: 0\r\nposture: closed (1)\r\nfolded: true\r\nvisible: 949x1840+629+0\r\nsize: 1080x2092\r\npostures: 1,2,3".into());
        let d = f.android.device("phone").expect("running");
        assert_eq!(d.layout_size(), d.screen_size());
        assert_eq!(std::mem::take(&mut *fake.console.lock().expect("console")), ["rotation"], "how it's turned");
        d.touch(1000.0, 2000.0, Phase::Down).expect("touch");
        d.play(&sim_core::gesture::tap(sim_core::geometry::Point::new(7.0, 9.0), Duration::ZERO)).expect("tap");
        assert_eq!(wait_for(&fake.display, 3), ["touch 1000 2000 down", "touch 7 9 down", "touch 7 9 up"]);
        assert!(fake.console.lock().expect("console").is_empty(), "no console round trip for a phone's touch");
    }

    /// `fold`, `unfold` and a posture return once emu shows the guest's new layout (#3056): its
    /// `fold status` says `view: waiting` until then, and a view that never goes out is an error
    /// within the wait.
    #[test]
    fn a_fold_returns_once_the_new_layout_is_on_screen() {
        const FOLDED: &str =
            "angle: 0\r\nposture: closed (1)\r\nfolded: true\r\nvisible: 949x1840+629+0\r\nsize: 1080x2092\r\npostures: 1,2,3";
        let f = fixture("foldwait");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let fake = fake_emulator(&f.android, "fold");
        let d = f.android.device("fold").expect("running");
        let statuses =
            |fake: &crate::testing::FakeEmulator| fake.console.lock().expect("console").iter().filter(|c| *c == "fold status").count();
        // The view waits for the guest: asked until it is shown.
        *fake.fold_status.lock().expect("status") = Some(format!("{FOLDED}\r\nview: waiting"));
        let (status, console) = (fake.fold_status.clone(), fake.console.clone());
        let shows = std::thread::spawn(move || {
            while console.lock().expect("console").iter().filter(|c| *c == "fold status").count() < 2 {
                sleep(Duration::from_millis(5));
            }
            *status.lock().expect("status") = Some(format!("{FOLDED}\r\nview: shown"));
        });
        d.fold_display(true).expect("fold");
        shows.join().expect("joined");
        let asked = statuses(&fake);
        assert!(asked >= 3, "asked until shown: {asked}");
        assert_eq!(fake.console.lock().expect("console")[0], "fold");
        // Shown already, or an emu that doesn't say: one look.
        for status in [format!("{FOLDED}\r\nview: shown"), FOLDED.to_owned()] {
            *fake.fold_status.lock().expect("status") = Some(status);
            fake.console.lock().expect("console").clear();
            d.posture(sim_core::fold::StockPosture::HalfOpen).expect("posture");
            d.fold(10.0).expect("angle");
            assert_eq!(*fake.console.lock().expect("console"), ["posture 2", "fold status", "sensor set hinge-angle0 10", "fold status"]);
        }
        // Still waiting at the end of the wait: an error that says what didn't happen.
        *fake.fold_status.lock().expect("status") = Some(format!("{FOLDED}\r\nview: waiting"));
        let console = fake.console.clone();
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, move || {
            console.lock().expect("console").iter().filter(|c| *c == "fold status").count() >= 2
        });
        fake.console.lock().expect("console").clear();
        let e = d.fold_display(false).expect_err("never shown");
        assert!(e.starts_with("`unfold` on fold: the emulator still showed the layout from before it 5.0 s later"), "{e}");
        assert!(e.contains("1080x2092"), "{e}");
        // The stock emulator isn't asked.
        let f = fixture("foldstock");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let fake = fake_stock_emulator(&f.android, "fold");
        let d = f.android.device("fold").expect("running");
        d.fold_display(true).expect("fold");
        assert_eq!(*fake.console.lock().expect("console"), ["fold"]);
    }

    /// The layout and touches follow the guest's display rotation as emu reports it (`rotation`),
    /// not the accelerometer: a turned phone whose guest stayed upright (auto-rotate off, a
    /// portrait-locked app) keeps its portrait layout.
    #[test]
    fn a_turned_devices_layout_and_folded_touches_are_turned() {
        let f = fixture("turned");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        let d = f.android.device("phone").expect("running");
        let panel = d.screen_size().expect("lcd");
        assert_eq!(d.layout_size(), Ok(panel), "the guest hasn't rotated");
        for (degrees, turn) in [(90, Rotation::Deg90), (180, Rotation::Deg180), (270, Rotation::Deg270), (0, Rotation::Deg0)] {
            *fake.rotation.lock().expect("rotation") = degrees;
            assert_eq!(d.rotation(), Ok(turn));
            assert_eq!(d.layout_size(), Ok(turn.turned(panel)), "{turn:?}");
        }
        // A phone's touches go as they are: emu turns them onto the panel.
        *fake.rotation.lock().expect("rotation") = 90;
        d.touch(2000.0, 100.0, Phase::Down).expect("touch");
        assert_eq!(wait_for(&fake.display, 1), ["touch 2000 100 down"]);
        // A folded Pixel Fold whose guest turned a quarter: its layout is 2092x1080, its frames
        // 1840x949.
        let f = fixture("turnedfold");
        f.android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).expect("fold");
        let fake = fake_emulator(&f.android, "fold");
        *fake.fold_status.lock().expect("status") =
            Some("angle: 0\r\nposture: closed (1)\r\nfolded: true\r\nvisible: 949x1840+629+0\r\nsize: 1080x2092\r\npostures: 1,2,3".into());
        *fake.rotation.lock().expect("rotation") = 90;
        let d = f.android.device("fold").expect("running");
        assert_eq!(d.layout_size(), Ok((2092, 1080)));
        d.touch(2092.0, 1080.0, Phase::Down).expect("touch");
        assert_eq!(wait_for(&fake.display, 1), ["touch 1840 949 down"], "the layout's corner on the frames' corner");
        // An emu that predates `rotation`, or a reply without it: upright.
        assert_eq!(display_rotation(&["KO: unknown command".into()]), Rotation::Deg0);
        assert_eq!(display_rotation(&["rotation: 45".into()]), Rotation::Deg0);
        assert_eq!(display_rotation(&["rotation: unknown".into(), "OK".into()]), Rotation::Deg0, "panel space");
        assert_eq!(display_rotation(&["rotation: 270".into()]), Rotation::Deg270);
        // The stock emulator: never asked.
        let f = fixture("turnedstock");
        f.android.create("stock", "system-images;android-36;google_apis;arm64-v8a", None).expect("stock");
        let fake = fake_stock_emulator(&f.android, "stock");
        let d = f.android.device("stock").expect("running");
        assert_eq!(d.rotation(), Ok(Rotation::Deg0));
        assert!(fake.console.lock().expect("console").is_empty());
    }

    #[test]
    fn held_buttons_and_keys_go_down_then_up() {
        let f = fixture("press");
        f.android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("phone");
        let fake = fake_emulator(&f.android, "phone");
        let d = f.android.device("phone").expect("running");
        d.press_button(Button::Home, Duration::from_millis(40)).expect("home");
        d.press_key(&f.android, 0x28, Duration::ZERO).expect("return");
        d.press_key(&f.android, 0x28, Duration::from_millis(15)).expect("return held");
        assert_eq!(
            wait_for(&fake.console, 6),
            [
                "event send EV_KEY:KEY_HOME:1",
                "event send EV_KEY:KEY_HOME:0",
                "event send EV_KEY:28:1",
                "event send EV_KEY:28:0",
                "event send EV_KEY:28:1",
                "event send EV_KEY:28:0",
            ]
        );
        assert!(d.press_button(Button::Siri, Duration::ZERO).expect_err("no Siri").contains("doesn't exist on Android"));
    }

    /// #5656: the stock console answers OK to a key and passes none on, so keys and text go through
    /// adb's `input`, off adb's command line (they may be a secret), and what only the console can do
    /// is refused.
    #[test]
    fn keys_under_the_stock_emulator_go_through_adb() {
        let f = fixture("stockkeys");
        f.android.create("old", "system-images;android-33;google_apis;arm64-v8a", None).expect("old");
        let tools = f.root.join("sdk/platform-tools");
        std::fs::create_dir_all(&tools).expect("tools");
        let sent = tools.join("sent");
        crate::testing::write_script(
            &tools.join("adb"),
            "case \"$*\" in *'shell -T') cat >> \"${0%/*}/sent\"; [ -e \"${0%/*}/fail\" ] && echo \"Error: Unknown command: 'pw'\"; exit 0;; esac\nexit 1\n",
        );
        let fake = fake_stock_emulator(&f.android, "old");
        let d = f.android.device("old").expect("running");
        let lines = || {
            let text = std::fs::read_to_string(&sent).unwrap_or_default();
            std::fs::remove_file(&sent).ok();
            text.trim_end().to_owned()
        };
        assert_eq!(d.type_text(&f.android, "it's\n", false, Duration::ZERO), Ok(false));
        assert_eq!(lines(), r"input text 'it'\''s' && input keyevent 66");
        assert_eq!(d.clear_text(&f.android), Ok(None), "injected keys have a Ctrl on API 33 too");
        assert_eq!(lines(), "input keycombination 113 29 && input keyevent 112");
        d.select_text(&f.android, Extent::Left, 1).expect("select");
        assert_eq!(lines(), "input keycombination 59 21");
        d.press_key(&f.android, 0x28, Duration::ZERO).expect("return");
        assert_eq!(lines(), "input keyevent 66");
        for refused in [
            d.check_button(Button::Home),
            d.button(Button::Home, Direction::Down),
            d.press_button(Button::Home, Duration::ZERO),
            d.key(0x28, Direction::Down),
            d.press_scancodes(&[158], Duration::ZERO),
            d.check_console_keys(),
        ] {
            assert!(refused.expect_err("no key").contains("stock emulator"));
        }
        assert!(fake.console.lock().expect("console").is_empty(), "no key was sent to the console");
        let image = f.root.join("sdk/system-images/android-31/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=31\nSystemImage.TagId=google_apis\n").expect("props");
        f.android.create("older", "system-images;android-31;google_apis;arm64-v8a", None).expect("older");
        let _older = fake_stock_emulator(&f.android, "older");
        let older = f.android.device("older").expect("running");
        assert!(older.clear_text(&f.android).expect_err("no chord").contains("needs API 33"), "it would type `a`");
        assert_eq!(lines(), "", "nothing was typed");
        std::fs::write(tools.join("fail"), "").expect("fail");
        let e = d.type_text(&f.android, "pw", false, Duration::ZERO).expect_err("input failed and exited 0");
        assert!(e.contains("Unknown command") && !e.contains("input text"), "{e}");
    }

    #[test]
    fn touchpad_swipes_run_in_order_over_one_session() {
        let f = fixture("swipe");
        add_image(&f, "android-36/ai-glasses/arm64-v8a", "ai-glasses");
        f.android.create("glasses", "system-images;android-36;ai-glasses;arm64-v8a", None).expect("glasses");
        let fake = fake_emulator(&f.android, "glasses");
        let d = f.android.device("glasses").expect("running");
        let t = Instant::now();
        d.touchpad_swipe((0, 0), (100, 10), Duration::from_millis(100)).expect("swipe");
        assert!(t.elapsed() >= Duration::from_millis(100), "the swipe takes its duration");
        let got = wait_for(&fake.console, 12);
        assert_eq!(got.len(), 12);
        assert_eq!((got[0].as_str(), got[1].as_str(), got[11].as_str()), ("touchpad 0 0 down", "touchpad 10 1 move", "touchpad 100 10 up"));
    }

    #[test]
    fn console_log_tail_reads_only_the_end() {
        let dir = std::env::temp_dir().join(format!("sa-tail-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let log = dir.join("simee/console.log");
        let naive = |n: usize| -> Vec<String> {
            let text = String::from_utf8_lossy(&std::fs::read(&log).expect("read")).into_owned();
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(n)..].iter().map(|l| (*l).to_owned()).collect()
        };
        assert!(console_log_tail(&dir, 5).is_empty(), "no log yet");
        // Long, with lines of every length, CRLFs and a non-UTF-8 byte.
        let mut text = Vec::new();
        for i in 0..200_000u32 {
            text.extend(format!("[{i:>8}] {}{}", "x".repeat((i % 97) as usize), if i % 7 == 0 { "\r\n" } else { "\n" }).bytes());
        }
        text.extend(b"bad \xff byte\nno newline at the end");
        std::fs::write(&log, &text).expect("write");
        for n in [0, 1, 2, 200, 5000] {
            assert_eq!(console_log_tail(&dir, n), naive(n), "last {n}");
        }
        assert_eq!(console_log_tail(&dir, 1), ["no newline at the end"]);
        assert_eq!(console_log_tail(&dir, 2)[0], "bad \u{fffd} byte", "kept, not an empty panel");
        std::fs::write(&log, "one\ntwo\n").expect("short");
        assert_eq!(console_log_tail(&dir, 200), ["one", "two"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exact_avd_names_resolve_without_a_scan() {
        let f = fixture("exact");
        f.android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        assert!(f.android.has_avd("pixel"));
        for not in ["", "pix", "../avd/pixel", "pixel/"] {
            assert!(!f.android.has_avd(not), "{not:?}");
        }
        assert_eq!(f.android.device("pixel").expect("exact").info.udid, "pixel");
        assert!(!f.android.has_avd("Pixel"), "exact case, whatever the filesystem");
        assert_eq!(f.android.device("Pixel").map(|d| d.info.udid), Ok("pixel".into()), "the scan still matches names loosely");
    }

    /// Where a listing's time goes, in this process: `scripts/bench/android-resolve.py --make-home`
    /// says how to run it (docs/benchmarks.md "Android device resolution").
    #[test]
    #[ignore = "a benchmark: needs SIMEE_BENCH_SDK and SIMEE_BENCH_AVD_HOME"]
    fn listing_cost() {
        let (Some(sdk), Some(home)) = (std::env::var_os("SIMEE_BENCH_SDK"), std::env::var_os("SIMEE_BENCH_AVD_HOME")) else {
            panic!("set SIMEE_BENCH_SDK and SIMEE_BENCH_AVD_HOME (scripts/bench/android-resolve.py --make-home DIR)");
        };
        let android = Android::new(Env { sdk_root: Some(sdk.into()), avd_home: home.into() });
        let measure = |label: &str, f: &dyn Fn()| {
            f();
            let mut ms: Vec<f64> = (0..1000)
                .map(|_| {
                    let start = Instant::now();
                    f();
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!("{label}: p50 {:.3} ms, p95 {:.3} ms", ms[500], ms[950]);
        };
        let avds = android.listed();
        let running = android.running_among(&avds);
        println!("{} AVDs", avds.len());
        measure("list the home", &|| drop(android.env.list_avds()));
        measure("resolve each AVD's directory", &|| drop(android.listed()));
        measure("look at each AVD's lock", &|| drop(android.running_among(&avds)));
        measure("describe each AVD", &|| {
            for (name, dir) in &avds {
                drop(android.describe_in(name, dir.as_deref(), &running));
            }
        });
        measure("devices (all of it)", &|| drop(android.devices()));
        measure("candidates of booted", &|| drop(android.candidates("booted")));
    }

    #[test]
    fn booted_loads_only_the_running_avds_and_any_named_like_it() {
        let f = fixture("candidates");
        assert!(!f.android.candidates("booted").1, "an empty home has no AVDs");
        for n in ["a", "b", "c"] {
            f.android.create(n, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        let udids = |query: &str| f.android.candidates(query).0.iter().map(|d| d.info.udid.clone()).collect::<Vec<_>>();
        assert_eq!((udids("booted"), f.android.candidates("booted").1), (Vec::<String>::new(), true), "none running, AVDs exist");
        assert_eq!(udids("a"), ["a", "b", "c"], "a name is matched against every AVD");
        let _fake = fake_emulator(&f.android, "b");
        assert_eq!(udids("booted"), ["b"], "the other configs aren't loaded");
        assert_eq!(udids("BOOTED"), ["b"]);
        // An AVD that is named `booted` is still selectable by that name, as `device` always did.
        f.android.create("booted", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        assert_eq!(udids("booted"), ["b", "booted"]);
        assert_eq!(f.android.device("booted").map(|d| d.info.udid), Ok("booted".into()));
    }

    /// An exact name is settled by one stat of its pointer: it works where the home can't be listed.
    #[test]
    fn an_exact_avd_name_resolves_without_listing_the_home() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture("nolist");
        f.android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let home = f.android.env.avd_home.clone();
        // Searchable but not readable: a path inside is reachable, the directory can't be listed.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o311)).expect("chmod");
        // (root lists it anyway: only then is there nothing to show)
        let listable = std::fs::read_dir(&home).is_ok();
        let found = f.android.device("pixel").map(|d| d.info.udid);
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
        assert_eq!(found, Ok("pixel".into()), "listable: {listable}");
    }

    #[test]
    fn a_running_avds_info_comes_from_its_config_alone() {
        let f = fixture("runinfo");
        f.android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Phone)).expect("create");
        let info = f.android.running_info("pixel").expect("info");
        assert_eq!((info.state, info.platform, info.form_factor), (DeviceState::Booted, Platform::Android, Some(FormFactor::Phone)));
        assert_eq!(f.android.running_info("no-such-avd"), None);
    }

    #[test]
    fn tvs_have_no_touch_screen() {
        let f = fixture("tv");
        add_image(&f, "android-34/android-tv/arm64-v8a", "android-tv");
        f.android.create("tv", "system-images;android-34;android-tv;arm64-v8a", None).expect("tv");
        let tv = f.android.device("tv").expect("tv");
        assert_eq!(tv.avd.as_ref().and_then(|a| a.get("hw.screen")), Some("no-touch"));
        let err = tv.touch(10.0, 10.0, Phase::Down).expect_err("no touch screen");
        assert!(err.starts_with("tv has no touch screen (hw.screen=no-touch)"), "{err}");
        assert!(tv.play(&[]).expect_err("no swipes either").contains("no touch screen"));
    }

    #[test]
    fn android_xr_images_make_headsets_and_glasses() {
        let f = fixture("xr");
        add_image(&f, "android-34/google-xr/arm64-v8a", "android-xr");
        add_image(&f, "android-36/ai-glasses/arm64-v8a", "ai-glasses");
        let headset = f.android.create("headset", "system-images;android-34;google-xr;arm64-v8a", None).expect("headset");
        assert_eq!((headset.form_factor, headset.label()), (Some(FormFactor::Vision), "Android XR · Vision".to_owned()));
        let d = f.android.device("headset").expect("headset");
        assert_eq!(d.screen_size(), Ok((2560, 2558)));
        assert_eq!(d.avd.as_ref().and_then(|a| a.get("hw.initialOrientation")), Some("landscape"));
        let glasses =
            f.android.create("glasses", "system-images;android-36;ai-glasses;arm64-v8a", Some(FormFactor::Vision)).expect("glasses");
        assert_eq!(glasses.sub_platform.map(|s| s.as_str()), Some("androidxr"));
        assert_eq!(f.android.device("glasses").expect("glasses").screen_size(), Ok((450, 450)));
        assert!(f.android.device("glasses").expect("glasses").is_glasses() && !d.is_glasses(), "a headset isn't glasses");
        assert!(d.state_dir().is_some_and(|dir| dir.ends_with("headset.avd/simee")), "{:?}", d.state_dir());
        let err = f.android.create("p", "system-images;android-34;google-xr;arm64-v8a", Some(FormFactor::Phone)).expect_err("phone");
        assert!(err.ends_with("boots Android XR · Vision devices, not phone"), "{err}");

        // XR controls are for Android XR devices, and go to a running one's console.
        let rotate = XrCommand::Rotate { x: 0.0, y: 0.5, z: 0.0 };
        assert_eq!(d.xr(&rotate), Err("headset isn't running; boot it first".into()));
        f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        let watch = f.android.device("watch").expect("watch");
        assert_eq!(watch.xr(&rotate), Err("XR controls need an Android XR device; watch is Wear OS · Watch".into()));
        let fake = fake_emulator(&f.android, "headset");
        let d = f.android.device("headset").expect("running headset");
        d.xr(&rotate).expect("rotate");
        d.xr(&XrCommand::Recenter).expect("recenter");
        assert_eq!(wait_for(&fake.console, 2), ["xr rotate 0 0.5 0", "xr recenter"]);
    }

    #[test]
    fn automotive_devices_drive_the_vehicle_hal() {
        let f = fixture("car");
        let image = f.android.env.sdk_root.clone().expect("sdk").join("system-images/android-34/android-automotive/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=android-automotive\n")
            .expect("props");
        let car = f.android.create("car", "system-images;android-34;android-automotive;arm64-v8a", None).expect("car");
        assert_eq!(car.form_factor, Some(FormFactor::Auto));
        f.android.create("watch", "system-images;android-34;android-wear;arm64-v8a", None).expect("watch");
        let watch = f.android.device("watch").expect("watch");
        assert!(
            watch
                .vehicle_set("gear", 0, "drive")
                .expect_err("not a car")
                .starts_with("the vehicle HAL needs an Android Automotive device (Automotive head unit); watch is Wear OS")
        );

        let d = f.android.device("car").expect("car");
        assert!(d.vehicle_set("warp_drive", 0, "1").expect_err("unknown").contains("unknown vehicle property"));
        assert!(d.vehicle_set("gear", 0, "fast").expect_err("bad value").contains("isn't a Int32 value"));
        assert_eq!(d.vehicle_set("gear", 0, "drive"), Err("car isn't running; boot it first".into()));

        let fake = fake_emulator(&f.android, "car");
        let d = f.android.device("car").expect("car");
        d.vehicle_set("gear", 0, "drive").expect("set");
        d.vehicle_set("HVAC_TEMPERATURE_SET", 49, "21.5").expect("set seat");
        let gear = d.vehicle_get("GEAR_SELECTION", 0).expect("get");
        assert_eq!((gear.property.as_str(), gear.id, gear.value.as_str()), ("GEAR_SELECTION", 0x1140_0400, "8"));
        let all = d.vehicle_list().expect("list");
        assert_eq!(all.iter().map(|r| r.value.as_str()).collect::<Vec<_>>(), ["8", "Toy Car"]);
        assert_eq!(
            wait_for(&fake.console, 4),
            ["car set 0x11400400 0 drive", "car set 0x15600503 49 21.5", "car get 0x11400400 0", "car list"]
        );
    }
}

/// Runs on every host: the Windows rules are data.
#[cfg(test)]
mod stop_tests {
    use super::{StopRequest, stop_request};
    use sim_core::exe::Os;

    #[test]
    fn windows_stops_a_child_through_its_console_and_unix_with_sigint() {
        assert_eq!(stop_request(Os::Unix, None, 7), StopRequest::Interrupt);
        assert_eq!(stop_request(Os::Unix, Some(5554), 7), StopRequest::Interrupt, "SIGINT needs no console");
        assert_eq!(stop_request(Os::Windows, Some(5554), 7), StopRequest::Console(5554));
        assert_eq!(stop_request(Os::Windows, None, 7), StopRequest::CtrlBreak(7), "no console yet: Ctrl+Break to its group");
    }
}

#[cfg(test)]
mod relaunch_tests {
    use super::*;

    /// A host whose only process is PID 42, started as `args`.
    struct ArgsHost(&'static str);

    impl listing::Host for ArgsHost {
        fn start(&self, _: i32) -> Option<u64> {
            None
        }
        fn args(&self, pid: i32) -> Option<String> {
            (pid == 42).then(|| self.0.to_owned())
        }
        fn listening(&self, _: i32) -> Vec<u16> {
            Vec::new()
        }
        fn pids(&self) -> Vec<i32> {
            vec![42]
        }
    }

    fn running(pid: i32) -> Running {
        Running { pid, avd_name: "pixel".into(), console_port: 5556, adb_port: 5557, avd_dir: None, simee: pid == 7 }
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    #[cfg(unix)]
    #[test]
    fn a_launch_check_passes_on_success_and_gives_the_last_line_on_failure() {
        assert_eq!(launch_check(sh("echo plan; echo note >&2"), Duration::from_secs(10)), Ok(()));
        let e = launch_check(
            sh("echo 'emu: warning' >&2; echo \"emu: error: unexpected argument '300'\" >&2; echo >&2; exit 1"),
            Duration::from_secs(10),
        );
        assert_eq!(e, Err("emu: error: unexpected argument '300'".into()));
        let e = launch_check(
            sh("echo 'unknown option: -bogus-flag' >&2; echo 'please use -help for a list of valid options' >&2; exit 1"),
            Duration::from_secs(10),
        );
        assert_eq!(e, Err("unknown option: -bogus-flag".into()), "names the flag, not the -help line");
        let e = launch_check(
            sh("echo \"emu: error: refusing stock flags that change what boots, which emu doesn't implement: -kernel /k (pass -simee-lenient-flags to ignore them with a warning)\" >&2; exit 1"),
            Duration::from_secs(10),
        )
        .expect_err("refused");
        assert!(e.contains("-kernel /k") && e.contains("-simee-lenient-flags"), "{e}");
        let e = launch_check(sh("exit 3"), Duration::from_secs(10)).expect_err("failed");
        assert!(e.starts_with("/bin/sh -dry-run exited"), "{e}");
        let e = launch_check(sh("sleep 5"), Duration::from_millis(100)).expect_err("too slow");
        assert!(e.contains("took more than"), "{e}");
        let e = launch_check(Command::new("/nonexistent/emu"), Duration::from_secs(1)).expect_err("missing");
        assert!(e.starts_with("starting /nonexistent/emu"), "{e}");
    }

    #[test]
    fn an_instance_command_line_comes_from_its_advertisement_else_the_process_table() {
        let root = std::env::temp_dir().join(format!("sa-relaunch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("running");
        std::fs::create_dir_all(&dir).expect("running dir");
        let env = Env { sdk_root: None, avd_home: root.join("avd") };
        let mut android =
            Android::with_host(env, std::sync::Arc::new(ArgsHost("/sdk/emulator/qemu/qemu-system-aarch64 -avd pixel -cores 6")));
        android.running_dir = Some(dir.clone());
        std::fs::write(
            dir.join("pid_7.ini"),
            "port.serial=5556\navd.name=pixel\ncmdline=\"/x/emu\" \"-avd\" \"pixel\" \"-memory\" \"4096\" \"-gpu\" \"swiftshader_indirect\"\nemulator=simee\n",
        )
        .expect("ad");
        let (simee, source) = android.instance_command_line(&running(7)).expect("advertised");
        assert_eq!(source, sim_core::relaunch::Source::Advertised);
        assert_eq!(simee, ["/x/emu", "-avd", "pixel", "-memory", "4096", "-gpu", "swiftshader_indirect"]);
        assert_eq!(sim_core::relaunch::carried_flags(&simee), ["-memory", "4096", "-gpu", "swiftshader_indirect"]);
        assert_eq!(android.pinned_in(&running(7)), None);
        std::fs::write(dir.join("pid_7.ini"), "port.serial=5556\navd.name=pixel\nproject.file=/p/a b/simee.toml\n").expect("ad");
        assert_eq!(android.pinned_in(&running(7)).as_deref(), Some("/p/a b/simee.toml"));
        // Stock 36.x advertises nothing: its command line is the process's.
        let (stock, source) = android.instance_command_line(&running(42)).expect("from ps");
        assert_eq!(source, sim_core::relaunch::Source::ProcessTable);
        assert_eq!(sim_core::relaunch::carried_flags(&stock), ["-cores", "6"]);
        assert_eq!(android.instance_command_line(&running(43)), None, "gone, and never advertised");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A synthetic AVD home of `avds` AVDs (pointer `.ini` and an empty directory each) and `ads`
    /// simee advertisements naming the first AVDs, each held by a live `sleep` child.
    #[cfg(unix)]
    fn synthetic_home(tag: &str, avds: usize, ads: usize) -> (PathBuf, Android, Vec<std::process::Child>) {
        let root = std::env::temp_dir().join(format!("sa-booted-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, dir) = (root.join("avd"), root.join("running"));
        std::fs::create_dir_all(&dir).expect("running dir");
        for n in 0..avds {
            let d = home.join(format!("avd{n}.avd"));
            std::fs::create_dir_all(&d).expect("avd dir");
            std::fs::write(home.join(format!("avd{n}.ini")), format!("path={}\n", d.display())).expect("pointer");
        }
        let kids: Vec<_> = (0..ads).map(|_| Command::new("sleep").arg("600").spawn().expect("sleep")).collect();
        for (n, kid) in kids.iter().enumerate() {
            let ad = format!("port.serial={}\navd.name=avd{n}\nemulator=simee\n", 5554 + 2 * n);
            std::fs::write(dir.join(format!("pid_{}.ini", kid.id())), ad).expect("ad");
        }
        let mut android = Android::with_host(Env { sdk_root: None, avd_home: home }, std::sync::Arc::new(ArgsHost("")));
        android.running_dir = Some(dir);
        (root, android, kids)
    }

    #[cfg(unix)]
    fn stop(root: &Path, mut kids: Vec<std::process::Child>) {
        for k in &mut kids {
            let _ = k.kill();
            let _ = k.wait();
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// `cargo test -p simee-android --release booted_candidates_bench -- --ignored --nocapture`
    #[cfg(unix)]
    #[test]
    #[ignore = "a bench: prints the median time of Android::candidates(\"booted\")"]
    fn booted_candidates_bench() {
        for avds in [10, 50, 200] {
            for ads in [0, 1, 8] {
                let (root, mut android, kids) = synthetic_home(&format!("b{avds}-{ads}"), avds, ads);
                // The real host: its process table is part of what the call costs.
                android.stock = std::sync::Arc::new(listing::StockCache::new(std::sync::Arc::new(host::Native)));
                let mut times: Vec<_> = (0..51)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        let (devices, any) = android.candidates("booted");
                        assert!(any);
                        assert_eq!(devices.len(), ads);
                        t.elapsed()
                    })
                    .collect();
                times.sort();
                println!("booted_candidates avds={avds} ads={ads} median={:?} min={:?}", times[25], times[0]);
                stop(&root, kids);
            }
        }
    }

    /// `cargo test -p simee-android --release booted_paths_bench -- --ignored --nocapture`: per AVD
    /// count, with one simee advertisement and the real host's process table, the median time of
    /// the process pass alone (`qemu_avds`), the fast path (`booted_among_advertised`) and the lock
    /// scan it replaces (`candidates_listed`), in 3 rounds.
    #[cfg(unix)]
    #[test]
    #[ignore = "a bench: prints the medians of booted's two paths"]
    fn booted_paths_bench() {
        fn median(f: &mut dyn FnMut()) -> std::time::Duration {
            let mut times: Vec<_> = (0..51)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed()
                })
                .collect();
            times.sort();
            times[25]
        }
        println!("host pids={}", listing::Host::pids(&host::Native).len());
        for avds in [101, 200, 400, 800] {
            let (root, mut android, kids) = synthetic_home(&format!("p{avds}"), avds, 1);
            android.stock = std::sync::Arc::new(listing::StockCache::new(std::sync::Arc::new(host::Native)));
            for round in 0..3 {
                let pass = median(&mut || {
                    std::hint::black_box(android.stock.qemu_avds());
                });
                let fast = median(&mut || {
                    let (devices, _) = android.booted_among_advertised("booted", android.advertised());
                    assert_eq!(devices.len(), 1);
                });
                let full = median(&mut || {
                    let (devices, _) = android.candidates_listed("booted", true, android.advertised());
                    assert_eq!(devices.len(), 1);
                });
                println!("booted_paths avds={avds} round={round} qemu_avds={pass:?} fast={fast:?} full={full:?}");
            }
            stop(&root, kids);
        }
    }

    /// Counts how often the host is asked about a process.
    #[cfg(unix)]
    struct CountingHost(std::sync::atomic::AtomicUsize, i32, &'static str);

    #[cfg(unix)]
    impl listing::Host for CountingHost {
        fn start(&self, _: i32) -> Option<u64> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            None
        }
        fn args(&self, pid: i32) -> Option<String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (pid == self.1).then(|| self.2.to_owned())
        }
        fn listening(&self, _: i32) -> Vec<u16> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![5560, 5561]
        }
        fn pids(&self) -> Vec<i32> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![self.1]
        }
    }

    #[cfg(unix)]
    fn booted_names(android: &Android) -> (Vec<String>, bool) {
        let (devices, any) = android.candidates("booted");
        (devices.into_iter().map(|d| d.info.udid).collect(), any)
    }

    #[cfg(unix)]
    #[test]
    fn booted_candidates_over_none_one_simee_one_stock_stale_and_several() {
        // None: no AVD at all (the caller falls to iOS), then AVDs with nothing running.
        let (root, android, kids) = synthetic_home("matrix-none", 0, 0);
        assert_eq!(booted_names(&android), (vec![], false));
        stop(&root, kids);
        let (root, android, kids) = synthetic_home("matrix-idle", 3, 0);
        assert_eq!(booted_names(&android), (vec![], true));
        let pid = std::process::id() as i32;
        // One stock emulator, found by its AVD's PID lock (no advertisement).
        std::fs::write(root.join("avd/avd1.avd/hardware-qemu.ini.lock"), pid.to_string()).expect("lock");
        let mut stock = Android::with_host(
            Env { sdk_root: None, avd_home: android.env.avd_home.clone() },
            std::sync::Arc::new(CountingHost(0.into(), pid, "qemu-system-aarch64 -avd avd1 -ports 5560,5561")),
        );
        stock.running_dir = android.running_dir.clone();
        assert_eq!(booted_names(&stock), (vec!["avd1".to_owned()], true));
        stop(&root, kids);
        // One simee, then several (ambiguous for `booted`, so both are candidates).
        for ads in [1, 2] {
            let (root, android, kids) = synthetic_home(&format!("matrix-{ads}"), 5, ads);
            let want: Vec<String> = (0..ads).map(|n| format!("avd{n}")).collect();
            assert_eq!(booted_names(&android), (want, true));
            stop(&root, kids);
        }
        // The same above the threshold, where only named AVDs are looked at.
        for ads in [1, 2] {
            let (root, android, kids) = synthetic_home(&format!("matrix-many-{ads}"), BOOTED_ADVERTISED_MIN_AVDS + 20, ads);
            let want: Vec<String> = (0..ads).map(|n| format!("avd{n}")).collect();
            assert_eq!(booted_names(&android), (want, true));
            stop(&root, kids);
        }
        // A stale advertisement (its process is gone) is no device.
        let (root, android, mut kids) = synthetic_home("matrix-stale", 3, 1);
        let _ = kids[0].kill();
        let _ = kids[0].wait();
        assert_eq!(booted_names(&android), (vec![], true));
        stop(&root, kids);
    }

    #[cfg(unix)]
    #[test]
    fn booted_with_a_simee_device_running_reads_no_other_avd() {
        let (root, android, kids) = synthetic_home("matrix-lazy", BOOTED_ADVERTISED_MIN_AVDS + 20, 1);
        let pid = std::process::id() as i32;
        for n in 1..20 {
            std::fs::write(root.join(format!("avd/avd{n}.avd/hardware-qemu.ini.lock")), pid.to_string()).expect("lock");
        }
        let host = std::sync::Arc::new(CountingHost(0.into(), pid, "/usr/bin/sleep 600"));
        let mut counted = Android::with_host(Env { sdk_root: None, avd_home: android.env.avd_home.clone() }, host.clone());
        counted.running_dir = android.running_dir.clone();
        assert_eq!(booted_names(&counted), (vec!["avd0".to_owned()], true));
        let asked = host.0.load(std::sync::atomic::Ordering::Relaxed);
        assert!(asked < 6, "one pass over the process table, not one probe per AVD: {asked}");
        stop(&root, kids);
    }

    #[cfg(unix)]
    #[test]
    fn booted_with_a_simee_device_and_a_stock_one_that_advertises_nothing_is_ambiguous() {
        let (root, android, kids) = synthetic_home("matrix-mixed", BOOTED_ADVERTISED_MIN_AVDS + 20, 1);
        let pid = std::process::id() as i32;
        std::fs::write(root.join("avd/avd7.avd/hardware-qemu.ini.lock"), pid.to_string()).expect("lock");
        let mut mixed = Android::with_host(
            Env { sdk_root: None, avd_home: android.env.avd_home.clone() },
            std::sync::Arc::new(CountingHost(0.into(), pid, "qemu-system-aarch64 -avd avd7 -ports 5560,5561")),
        );
        mixed.running_dir = android.running_dir.clone();
        assert_eq!(booted_names(&mixed), (vec!["avd0".to_owned(), "avd7".to_owned()], true));
        stop(&root, kids);
    }
}
