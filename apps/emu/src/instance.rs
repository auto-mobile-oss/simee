//! Per-AVD runtime state: disk images under `<avd>/simee/`, the instance lock, boot config.
//!
//! The stock emulator's own files in the AVD directory (qcow2 overlays, snapshots) are never
//! touched, so the same AVD keeps working with both. What a boot involves is decided first, with
//! no side effects, as a [`BootPlan`] (`emu -avd NAME -dry-run` prints it on any host); the
//! [`Instance`] that creates the disks and runs the plan exists only on Apple silicon.
#[cfg(boots)]
use std::fs::File;
#[cfg(boots)]
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(boots)]
use anyhow::{Context, Result, bail};
use emu_avd::gpu::NoGl;
use emu_avd::pick::{self, AngleImage, default_egl, own_angle_fault, pipe_gles, takes_bootconfig};
use emu_avd::{Avd, BootConfig};
use emu_vmm::layout::slots;
use emu_vmm::{DiskMode, DiskPatch, DiskSpec};
use sim_core::guest_flags;
use sim_core::host_class::HostClass;
use sim_core::platform::{AndroidOs, SubPlatform};

use crate::args::Opts;

#[cfg(boots)]
const CACHE_BYTES: u64 = 66 << 20;

/// Kernel arguments the stock board passes for ranchu images.
const BASE_CMDLINE: &str = "8250.nr_uarts=1 no_timer_check console=ttyAMA0,38400 keep_bootcon earlyprintk=ttyAMA0 \
                            ndns=2 loop.max_part=7 printk.devkmsg=on bootconfig mac80211_hwsim.radios=0";

/// Kernel arguments stock's x86 board passes (software mode, #55), with the console on the first
/// 8250 UART instead of stock's `console=0`, as on arm64. The image's own `kernel_cmdline.txt`
/// adds the rest (`clocksource=pit` on x86_64).
///
/// Plus `kfence.sample_interval=0`. These kernels build KFENCE with static keys
/// (`CONFIG_KFENCE_STATIC_KEYS`), so every 500 ms its sampling flips a branch inside every slab
/// allocation, live-patching kernel text through an `int3`. Under the multi-threaded TCG of QEMU, which ran these guests up to v0.6.0,
/// another vCPU can execute the breakpoint after the patch has finished. Guests panicked with
/// `int3` in `__kmem_cache_alloc_node`, three CPUs at once, and each flip also invalidates
/// translations of that code, simee's own CPU's too. With hardware virtualization the CPU keeps that coherent,
/// so other boards keep KFENCE.
///
/// And `tsc=noirqtime` (#5009). A real-time guest thread that polls with sleeps shorter than it takes
/// to arm the timer never leaves its CPU, and what it waits for may need that CPU. Linux holds
/// real-time threads to 95% of a CPU for that case, but not while it counts interrupt time apart: a
/// thread interrupted by its own timer all the time looks half idle.
const X86_CMDLINE: &str = "8250.nr_uarts=1 no_timer_check console=ttyS0,38400 keep_bootcon ndns=2 loop.max_part=7 printk.devkmsg=on \
                           bootconfig mac80211_hwsim.radios=0 kfence.sample_interval=0 tsc=noirqtime";

/// Without `-show-kernel`, only messages below KERN_ERR reach the console (emergencies, alerts,
/// criticals, so init's FATAL lines). The PL011 traps twice per byte, and booting printed 230 KB
/// on it, 88% of all vCPU exits (~0.6 vCPU-s per boot, ~2.5 µs per byte in the writer, often
/// init). Stock (`SetupParameters.cpp`) passes `console=0` then and prints nothing; with
/// `-show-kernel` it passes `console=ttyAMA0,38400`, as simee always does. This keeps critical
/// lines in `console.log`, panics included (`panic()` raises the console level). One sysrq-c test
/// found console.log empty: each reset used to recreate the file, wiping the panic; it's opened
/// once per process now. Use `-show-kernel` or `EMU_CONSOLE=full` to debug boots; dmesg still has
/// everything.
const QUIET_CONSOLE: &str = "loglevel=3";

/// Every message on the console: `-show-kernel`, or `EMU_CONSOLE=full` (console.log only).
fn full_console(opts: &Opts) -> bool {
    opts.show_kernel || std::env::var("EMU_CONSOLE").is_ok_and(|v| v == "full")
}

/// The logcat filter the user asked for: `-logcat`'s, everything with `-logcat-output` alone,
/// else silent (`*:S`): the stream is discarded then (stock's null chardev).
fn user_logcat_filter(opts: &Opts) -> &str {
    match (&opts.logcat, &opts.logcat_output) {
        (Some(tags), _) => tags,
        (None, Some(_)) => "*:V",
        (None, None) => "*:S",
    }
}

/// Whether emu follows the guest's display rotation: on the form factors whose displays turn
/// ([`sim_core::rotation::turns`]), from the lines the guest logs when it rotates, on images with
/// a logcat console (bootconfig, API 31 and later). Images without one (API 29 and 30) aren't
/// followed, and their logcat filter stays the user's: it goes through `qemu.cmdline`, which holds
/// [`PROP_VALUE_MAX`] bytes, and the rotation tags would take the default past it (logcat then
/// shows every tag). There `rotation` says it doesn't know ([`rotation_unknown`]).
fn follows_rotation(avd: &Avd) -> bool {
    sim_core::rotation::turns(avd.profile().kind.form_factor) && takes_bootconfig(avd)
}

/// Whether the guest may turn its display without emu knowing: a display that turns on an image
/// whose rotation emu doesn't follow ([`follows_rotation`]). Frames and touches stay in panel
/// space there, and the console's `rotation` answers `unknown` rather than a turn it never read.
#[cfg_attr(not(hv), allow(dead_code))]
pub fn rotation_unknown(avd: &Avd) -> bool {
    sim_core::rotation::turns(avd.profile().kind.form_factor) && !follows_rotation(avd)
}

/// The guest's logcat filter for `goldfish-logcat` (`logcat -f /dev/hvc1 ${ro.boot.logcat}`):
/// the user's ([`user_logcat_filter`]), plus, on a device whose display turns, the lines that
/// report its rotation ([`sim_core::rotation::ROTATION_TAGS`], a few per rotation or app start)
/// and, on a foldable, its window transitions ([`sim_core::rotation::TRANSITION_TAGS`]) for emu
/// to read. Anything else stays unformatted in the guest unless the user asked for it.
fn logcat_filter(avd: &Avd, opts: &Opts) -> String {
    let user = user_logcat_filter(opts);
    if !follows_rotation(avd) {
        return user.to_owned();
    }
    let parsed = sim_core::logcat::Filter::parse(user);
    let mut guest = sim_core::logcat::with_tags(&parsed, &sim_core::rotation::ROTATION_TAGS);
    // A foldable's view waits for the guest's display-change transition to end (#3056).
    if sim_core::fold::Hinge::from_config(|k| avd.get(k).map(str::to_owned)).is_some() {
        guest = sim_core::logcat::with_tags(&guest, &sim_core::rotation::TRANSITION_TAGS);
    }
    if guest == parsed { user.to_owned() } else { guest.spec() }
}

#[cfg(boots)]
pub struct Instance {
    avd: Avd,
    /// Console port (the `emulator-<port>` serial).
    pub console_port: u16,
    /// adb's port: the console port + 1, or the second of `-ports`.
    pub adb_port: u16,
    /// `-id`: the instance id the advertisement shows (the AVD name when unset).
    pub instance_id: Option<String>,
    /// Latest guest frame, when host rendering is on.
    pub display: Option<std::sync::Arc<emu_vmm::display::FrameStore>>,
    gpu_lib64: Option<PathBuf>,
    /// Input handles of the current run, for the console and desktop.
    pub inputs: std::sync::Arc<std::sync::Mutex<Option<emu_vmm::Inputs>>>,
    /// Sensor values, shared by the guest's sensors HAL and the console.
    pub sensors: std::sync::Arc<emu_vmm::pipe::sensors::Sensors>,
    /// Guest clipboard, shared with the console.
    pub clipboard: std::sync::Arc<emu_vmm::pipe::clipboard::Clipboard>,
    pub fingerprint: std::sync::Arc<emu_vmm::pipe::fingerprint::Fingerprint>,
    pub gps: std::sync::Arc<emu_vmm::pipe::gps::Gps>,
    pub battery: std::sync::Arc<emu_vmm::devices::goldfish_battery::Battery>,
    /// The guest's clock (#187): the console's `clock` changes it, the machine binds it at each
    /// boot (a reboot starts it over at real time).
    #[cfg_attr(not(hv), allow(dead_code))]
    pub clock: std::sync::Arc<emu_vmm::clock::GuestClock>,
    /// The whole-system profiler (#186): the console's `profile` runs it, the machine binds it to
    /// each boot's vCPUs.
    #[cfg_attr(not(hv), allow(dead_code))]
    pub profiler: std::sync::Arc<emu_vmm::profile::hub::Hub>,
    /// Disks whose writes wait for space on the host (console `disk status`).
    pub disk_waits: std::sync::Arc<emu_vmm::virtio::blk::Waits>,
    pub telephony: std::sync::Arc<emu_vmm::telephony::Telephony>,
    /// The `bluetooth` port's link to its group's netsimd (#435), for the life of the process;
    /// `None`: the built-in controller.
    pub bt_netsim: Option<std::sync::Arc<emu_vmm::bt::netsim::Link>>,
    /// The simulated BLE peripheral beside the guest on that netsimd (the console's `ble`, #2524).
    pub ble: std::sync::Arc<emu_vmm::bt::ble::Ble>,
    /// What `network speed|delay` (and `-netspeed`/`-netdelay`) ask for: the console writes it,
    /// the guest's NAT shapes by it, and it survives a guest reset.
    pub network: std::sync::Arc<std::sync::Mutex<sim_core::network::Conditions>>,
    /// When each TCP connection the guest opened through the NAT started (`network flows`).
    pub nat_flows: std::sync::Arc<std::sync::Mutex<sim_core::network::NatFlows>>,
    /// The console's `redir` table (#3149): it lives as long as the process, so redirections
    /// outlive a guest reboot and end when emu stops.
    pub redirects: std::sync::Arc<emu_vmm::net::redirect::Redirects>,
    /// The tap on the sound card's playback, started and stopped by the console's `audio capture`.
    pub audio_tap: std::sync::Arc<emu_vmm::audio::tap::Tap>,
    /// What gRPC `injectAudio` feeds the card's capture (served on the hypervisor's boots).
    #[cfg_attr(not(hv), allow(dead_code))]
    pub audio_inject: std::sync::Arc<emu_vmm::audio::inject::Inject>,
    /// Whether the guest has finished booting: set by its `bootcomplete` event, cleared when it
    /// resets. gRPC `getStatus` reports it and `-quit-after-boot` waits for it.
    #[cfg_attr(not(hv), allow(dead_code))]
    pub booted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Android XR images: the guest's XR service link.
    pub xr: Option<std::sync::Arc<emu_vmm::pipe::xr::Xr>>,
    /// The vehicle HAL channel, for Automotive images only (as stock).
    pub car: Option<std::sync::Arc<emu_vmm::pipe::car::Car>>,
    /// The virtio-balloon's handle (`-balloon`), shared by the machine and the console's
    /// `memory`: its size and target and the guest's statistics. Only a hypervisor boot has the
    /// device; software mode leaves it out.
    pub balloon: Option<std::sync::Arc<emu_vmm::virtio::balloon::Control>>,
    /// The adb port, bound for the life of the process so a guest reset reboots on it.
    adb: std::sync::Arc<emu_vmm::pipe::adb::AdbListener>,
    /// `-shell`: host input for the guest console, which each boot's UART attaches to.
    #[cfg_attr(not(hv), allow(dead_code))]
    pub console_in: Option<std::sync::Arc<emu_vmm::devices::pl011::ConsoleIn>>,
    /// The disks a first boot is making, and whether the guest's flushes reach the drive (#3273).
    pub new_disks: std::sync::Arc<crate::first_boot::NewDisks>,
    _lock: Option<File>,
    /// The locks of `-data`'s, `-cache`'s, `-encryption-key`'s and `-sdcard`'s files ([`lock_disk`]), when their
    /// writes go to disk.
    _disk_locks: Vec<File>,
    /// This process's claim on its console port ([`claim_port`]).
    _port_claim: File,
    /// `<avd>/simee/console.log`, truncated when the process starts; every boot appends.
    console_log: File,
    /// Where logcat's stream goes (`-logcat`, `-logcat-output`), for the life of the process.
    pub logcat: Option<emu_vmm::virtio::console::Spool>,
    /// The first boot of an API 29/30 user image, which authorizes the host's adb key from a
    /// debug boot (#2295, [`crate::authorize`]).
    #[cfg_attr(not(hv), allow(dead_code))]
    first_boot_key: Option<std::sync::Arc<crate::authorize::FirstBoot>>,
}

/// The `bluetooth` port's netsimd link (#435), when the device is in a netsim group: joined (or
/// started) and recorded in `<avd>/simee/netsim.json`. Any failure prints why and leaves the
/// built-in controller. With the link, what a BLE peripheral joins the same netsimd by (#2524).
#[cfg(boots)]
fn join_netsim(avd: &Avd, opts: &Opts, state_dir: &Path) -> Option<(std::sync::Arc<emu_vmm::bt::netsim::Link>, emu_vmm::bt::ble::Radio)> {
    let _ = std::fs::remove_file(state_dir.join(sim_core::netsim::JOINED_FILE));
    let links = std::fs::read_to_string(state_dir.join("links.json")).ok();
    let (group, from) =
        match crate::netsim::group(opts.bt_netsim.as_deref(), std::env::var("SIMEE_BT_NETSIM").ok(), links.as_deref(), &avd.name) {
            Ok(Some(g)) => g,
            Ok(None) => return None,
            Err(e) => {
                eprintln!("emu: bluetooth: {e}; using the built-in controller");
                return None;
            }
        };
    let sdk = avd.sdk_root.clone().unwrap_or_else(|| emu_avd::Env::from_env().sdk_or_default());
    let netsimd = crate::netsim::netsimd_path(&sdk, std::env::var_os("SIMEE_NETSIMD").map(PathBuf::from));
    let device = sim_core::netsim::DeviceInfo {
        name: avd.name.clone(),
        // Stable per AVD, so its bonds survive a reboot.
        address: emu_vmm::bt::address_for(avd.dir.as_os_str().as_encoded_bytes()),
        version: format!("simee-emu {}", env!("CARGO_PKG_VERSION")),
        // Stock sends the image's `ro.build.version.sdk`, which has no minor release: 37 for 37.2.
        sdk_version: avd.api_level().map(|a| a.to_string()).unwrap_or_default(),
        arch: avd.get("hw.cpu.arch").unwrap_or_default().to_string(),
        // Empty: netsimd writes the address it gave into the file `avd_path` names (stock's
        // `<avd>/netsim.ini`), and simee never writes stock files in an AVD directory.
        ..Default::default()
    };
    match crate::netsim::join(&group, &netsimd, &device) {
        Ok((link, joined)) => {
            eprintln!(
                "emu: bluetooth: joined netsim group {group} ({from}) as {} on netsimd pid {} (instance {}, port {})",
                joined.address, joined.pid, joined.instance, joined.tcp_port
            );
            if let Err(e) = crate::netsim::record(state_dir, &joined) {
                eprintln!("emu: bluetooth: {e:#}");
            }
            Some((link, emu_vmm::bt::ble::Radio { addr: crate::netsim::addr(joined.tcp_port), group, device }))
        }
        Err(e) => {
            eprintln!("emu: bluetooth: not joining netsim group {group} ({e:#}); using the built-in controller");
            None
        }
    }
}

/// What the environment asks Android's timeouts to be multiplied by, as given: what isn't a number is the boot's to refuse.
fn timeouts_var() -> Option<String> {
    std::env::var_os(emu_avd::slow_guest::MULTIPLIER_ENV).map(|v| v.to_string_lossy().into_owned())
}

/// Whether simee's own arm64 CPU runs the guest (`EMU_ARM_CPU=interpreter`), which needs Android's timeouts stretched.
pub fn arm_cpu_is_emulated() -> anyhow::Result<bool> {
    #[cfg(hv)]
    return Ok(emu_vmm::hv::arm::cpu()? == emu_vmm::hv::arm::Cpu::Interpreter);
    #[cfg(not(hv))]
    Ok(false)
}

/// `EMU_ARM_TRIMS`'s value, as given: what isn't a trim is the boot's to refuse.
pub fn trims_var() -> Option<String> {
    std::env::var_os(emu_avd::soft_trim::ENV).map(|v| v.to_string_lossy().into_owned())
}

/// `EMU_GUEST_HEAP`'s value; what isn't UTF-8 is the boot's to refuse.
pub fn java_heap_var() -> Option<String> {
    std::env::var_os(emu_avd::java_heap::ENV).map(|v| v.to_string_lossy().into_owned())
}

/// How many times a boot would stretch Android's timeouts, and when, for `-dry-run`; a value the boot refuses is an error.
pub fn dry_run_timeouts(opts: &Opts) -> anyhow::Result<(u32, &'static str)> {
    if arm_cpu_is_emulated()? {
        let times = emu_avd::slow_guest::interpreted(timeouts_var().as_deref()).map_err(anyhow::Error::msg)?;
        return Ok((times, ""));
    }
    timeouts_of(timeouts_var().as_deref(), cfg!(soft), opts.accel)
}

/// [`dry_run_timeouts`] for the variable's value `var`, on a host whose guests may run on an emulated CPU (`software`).
fn timeouts_of(var: Option<&str>, software: bool, accel: Option<bool>) -> anyhow::Result<(u32, &'static str)> {
    // `-accel on` is KVM or an error.
    let maybe_emulated = software && accel != Some(true);
    let times = emu_avd::slow_guest::multiplier(var, maybe_emulated).map_err(anyhow::Error::msg)?;
    // Which CPU it will be, the boot finds out.
    let when = if var.is_none() && accel.is_none() { " if the guest's CPU is emulated" } else { "" };
    Ok((times, when))
}

/// What asks this boot for the image as shipped (`emu_avd::unmodified`), if anything does. An error when something else asks for a
/// change to the image, or the AVD's setting can't be read.
pub fn unmodified_image(avd: &Avd, opts: &Opts) -> anyhow::Result<Option<String>> {
    unmodified_with(avd, opts, timeouts_var().as_deref())
}

/// [`unmodified_image`], `timeouts` being `EMU_TIMEOUT_MULTIPLIER`'s value.
fn unmodified_with(avd: &Avd, opts: &Opts, timeouts: Option<&str>) -> anyhow::Result<Option<String>> {
    use emu_avd::unmodified::{CONFIG_KEY, asked, refuse_changes};
    let by = asked(opts.unmodified_image, avd.get(CONFIG_KEY)).map_err(anyhow::Error::msg)?;
    if let Some(by) = &by {
        let stretched = emu_avd::slow_guest::multiplier(timeouts, false).map_err(anyhow::Error::msg)? > 1;
        let changes = [
            ("-debug-boot", opts.debug_boot),
            ("-balloon", opts.balloon),
            ("-allow-suspend (or simee.suspend=allow)", opts.allow_suspend || avd.get(emu_avd::suspend::CONFIG_KEY) == Some("allow")),
            (emu_avd::slow_guest::MULTIPLIER_ENV, stretched),
            ("a CA declared for this AVD (simee keeps it in simee/system-ca)", !emu_avd::system_ca::declared(&avd.dir).0.is_empty()),
        ];
        refuse_changes(by, &changes).map_err(anyhow::Error::msg)?;
    }
    Ok(by)
}

/// Whether Android may sleep on this boot (`emu_avd::suspend`): on Hypervisor.framework, whose backend answers the guest's suspend, and on
/// simee's own x86 board on Linux. An error where the flag asks for it and it can't be, or the AVD's setting can't be read.
pub fn may_suspend(avd: &Avd, opts: &Opts) -> std::result::Result<bool, String> {
    const X86_64: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    const ARM64: bool = cfg!(target_os = "macos");
    let can = if avd.is_x86_64() { X86_64 } else { ARM64 };
    emu_avd::suspend::asked(opts.allow_suspend, avd.get(emu_avd::suspend::CONFIG_KEY), can)
}

#[cfg(boots)]
impl Instance {
    /// The AVD's directory.
    #[cfg_attr(not(soft), allow(dead_code))]
    pub fn avd_dir(&self) -> &Path {
        &self.avd.dir
    }

    /// Writes out what emu's logs still hold in this process: logcat's queue ([`flush_output`]),
    /// stdout and stderr (`emu.log` when a launcher redirects them, the kernel's lines with
    /// `-show-kernel`) and `console.log`. The process exits without flushing them
    /// (`emu_hvf::host::exit_now`), so this runs first.
    pub fn flush_logs(&self) {
        flush_output(self.logcat.as_ref(), false);
        let _ = (&self.console_log).flush();
    }

    pub fn prepare(avd: &Avd, opts: &Opts) -> Result<Instance> {
        let unmodified = unmodified_image(avd, opts)?;
        may_suspend(avd, opts).map_err(anyhow::Error::msg)?;
        let dir = emu_avd::state_dir(&avd.dir);
        emu_avd::private::private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let lock = if opts.read_only {
            None
        } else {
            let at = dir.join("instance.lock");
            let f = File::create(&at)?;
            match emu_avd::volume::take_lock(&f, &at) {
                Ok(()) => Some(f),
                Err(emu_avd::volume::LockError::Held) => {
                    bail!("AVD '{}' is already running (use -read-only to start another instance)", avd.name);
                }
                Err(emu_avd::volume::LockError::Unsafe(why)) => {
                    bail!(
                        "not starting '{}': {why} in {}, so a second emulator could corrupt its disks (docs/storage.md)",
                        avd.name,
                        dir.display()
                    );
                }
            }
        };
        if opts.wipe_data && opts.read_only {
            bail!("-wipe-data and -read-only can't be combined");
        }
        let sdcard = sdcard_image(avd, opts);
        if opts.images.sdcard.is_some() && sdcard.is_none() {
            // Stock's words for the same AVD.
            eprintln!("emu: warning: Emulated hardware doesn't support SD Cards. -sdcard option ignored.");
        }
        if let Some(card) = sdcard.as_ref().filter(|c| !c.is_file()) {
            bail!("-sdcard {}: no such file", card.display());
        }
        // `-data`, `-cache`, `-encryption-key` and `-sdcard`: never stock's files, and one writer per file
        // (#3592). Under `-read-only` their writes stay in memory, so any file may be read; a
        // missing one isn't created.
        let mut disk_locks = Vec::new();
        for (flag, file) in [
            ("data", &opts.images.data),
            ("cache", &opts.images.cache),
            ("encryption-key", &opts.images.encryption_key),
            ("sdcard", &sdcard),
        ] {
            match file {
                Some(d) if opts.read_only => {
                    if !d.exists() {
                        bail!("-{flag} {}: no such file; with -read-only emu keeps writes in memory and doesn't create it", d.display());
                    }
                }
                Some(d) => disk_locks.push(lock_disk(&disk_lock_dir(), flag, &checked_disk(avd, flag, d)?)?),
                None => {}
            }
        }
        if opts.wipe_data {
            // The disks the flags name are the ones this boot resets (#3592).
            let disks = [userdata_image(avd, opts), cache_image(avd, opts), key_image(avd, opts)];
            let made = disks.each_ref().map(|d| crate::first_boot::made_at(d));
            wipe(&dir, &[disks, made].concat())?;
            // Without its user data, what is left of a golden's clone would come back.
            if opts.images.data.is_none() {
                emu_avd::golden_clone::discard(&dir)?;
            }
        }
        if opts.writable_system {
            for (image, own, copy) in writable_images(avd, opts) {
                if let Some(warning) = writable_copy(&image, &own, &copy, !opts.read_only)? {
                    eprintln!("emu: {warning}");
                }
            }
        }
        // User data starts as an empty ext4 filesystem (like stock): the guest mounts it, then
        // vold sets up metadata encryption in place. The metadata partition starts blank and is
        // formatted by the guest (`formattable` in the fstab). The ext4 formatter is native
        // (`emu-ext4`) and writes only metadata, so the image stays sparse. `-data` names another
        // file, created the same way when it is missing, as stock 37.2.13 creates it (#3592).
        let userdata = userdata_image(avd, opts);
        let (cache, key) = (cache_image(avd, opts), key_image(avd, opts));
        let cloned = opts.images.data.is_none() && goldens_clone(avd, &dir, opts.read_only)?;
        let host_boot = emu_hvf::host::host_boot();
        if !opts.read_only
            && !cloned
            && crate::first_boot::clear(&[&userdata, &cache, &key], host_boot.as_deref()).context("an interrupted first boot's disks")?
        {
            eprintln!("emu: the first boot of '{}' was interrupted: starting it over", avd.name);
        }
        // A first boot, as stock tells one: no user data yet (a new AVD, or `-wipe-data`).
        // One that `emu` was killed in goes on as a later boot does, on the disks it made.
        let goes_on = !cloned && crate::first_boot::goes_on(&userdata, host_boot.as_deref());
        let first_boot = !cloned && !goes_on && !userdata.exists();
        // The disks it makes get their names when it is over (`first_boot`). Under `-read-only` the
        // guest's writes are discarded, so what is made here is all there will be.
        let mut new_disks = Vec::new();
        let mut making = |disk: &Path| {
            if (cloned || goes_on) && opts.read_only {
                return crate::first_boot::opened(disk).unwrap_or_else(|| disk.to_path_buf());
            }
            if cloned && crate::first_boot::opened(disk).is_none() {
                return disk.to_path_buf();
            }
            if !(first_boot || cloned || goes_on) || opts.read_only || disk.symlink_metadata().is_ok() {
                return disk.to_path_buf();
            }
            new_disks.push(disk.to_path_buf());
            crate::first_boot::made_at(disk)
        };
        let data = userdata.clone();
        let (userdata, cache, key) = (making(&userdata), making(&cache), making(&key));
        // Only the hypervisor's boots rebuild their machine on a guest reset, which the
        // authorization's reboot relies on. Decided before user data exists: its marker
        // (`authorize-pending`) is what makes a start after an interrupted first boot retry.
        let first_boot_key = if let Some(by) = &unmodified {
            use emu_avd::debug_boot::{FirstBootKey, authorize_pending, first_boot_key};
            if matches!(first_boot_key(&avd.sysdir, first_boot || authorize_pending(&dir)), FirstBootKey::Authorize(_)) {
                eprintln!("emu: warning: {by}: this image takes the host's adb key only from a changed ramdisk, so adb says unauthorized");
            }
            None
        } else if cfg!(hv) {
            let env = goldens_env(avd);
            let host = crate::authorize::Host { adb: env.sdk_adb(), android_dir: emu_avd::adbkey::android_dir() };
            crate::authorize::decide(&avd.sysdir, &dir, first_boot, opts.read_only, opts.debug_boot, host)
        } else {
            None
        };
        if first_boot {
            create_userdata(&userdata, opts.images.data_bytes.unwrap_or_else(|| avd.data_partition_bytes()))?;
        }
        let new_cache = !cache.exists();
        emu_vmm::disk::ensure_sparse(&cache, opts.images.cache_bytes.unwrap_or(CACHE_BYTES))?;
        for (flag, asked, disk, made) in
            [("partition-size", opts.images.data_bytes, &userdata, first_boot), ("cache-size", opts.images.cache_bytes, &cache, new_cache)]
        {
            if let Some(notice) = kept_size(flag, asked.filter(|_| !made), std::fs::metadata(disk)?.len()) {
                eprintln!("emu: warning: {notice}");
            }
        }
        let key_src = avd.sysdir.join("encryptionkey.img");
        if key_src.is_file() {
            if !key.exists() {
                emu_avd::golden::clone_file_atomic(&key_src, &key)?;
            }
        } else {
            emu_vmm::disk::ensure_sparse(&key, 18 << 20)?;
        }
        if first_boot && !opts.read_only {
            crate::first_boot::made(&data, host_boot.as_deref()).context("noting the new device's disks")?;
        }
        let (console_port, port_claim) = claim_ports(opts, &dir)?;
        // Opened once per process, not per boot: a guest reset (a panic's reboot) keeps what
        // the boot before it wrote, panic text included.
        let console_log = emu_avd::private::private_file(&dir.join("console.log"))
            .with_context(|| format!("creating {}", dir.join("console.log").display()))?;
        let adb_port = opts.adb_port.unwrap_or(console_port + 1);
        let adb = emu_vmm::pipe::adb::AdbListener::bind(adb_port).with_context(|| format!("binding adb port {adb_port}"))?;
        // A guest whose GLES the host's renderer can't serve boots without it (`-no-renderer`; it
        // is refused otherwise).
        let gpu_lib64 = if cfg!(boots) && !host_gl_missing(avd) { renderer(avd) } else { None };
        if cfg!(boots) && host_gl_missing(avd) {
            eprintln!("emu: {NO_HOST_GL}");
        } else if cfg!(boots) && gpu_lib64.is_none() {
            eprintln!("emu: {NO_RENDERER_SDK}");
        }
        // Before anything is derived from the renderer's directory: Google's, when simee's own is
        // the default, doesn't run here, and this boot can do with Google's.
        let may_fall_back =
            crate::renderer_check::google_may_run(cfg!(soft), opts.gpu.as_deref(), avd.get("hw.gpu.mode"), emu_avd::gpu::System::host());
        let fallback = gpu_lib64
            .as_ref()
            .and(avd.sdk_root.as_deref())
            .filter(|_| may_fall_back)
            .and_then(|root| crate::renderer_check::fallback(root, draws_on_host_gpu(avd, opts)));
        let fell_back = fallback.is_some();
        let gpu_lib64 = match fallback {
            Some(google) => {
                eprintln!("{}", google.notice);
                Some(google.lib64)
            }
            None => gpu_lib64,
        };
        if let Some(lib64) = &gpu_lib64
            && !fell_back
        {
            // The choice is said without -verbose when it is the fork's, or when a source was
            // passed over (the fork is the default and isn't installed: Google's loads).
            let choice = avd.sdk_root.as_deref().and_then(emu_sdk::renderer::choose_lenient).filter(|c| &c.lib64 == lib64);
            match choice {
                Some(c) if opts.verbose || !c.skipped.is_empty() || c.source == emu_sdk::renderer::Source::Fork => {
                    eprintln!("emu: gfxstream renderer from {} ({})", lib64.display(), renderer_why(&c));
                }
                None if opts.verbose => eprintln!("emu: gfxstream renderer from {}", lib64.display()),
                _ => {}
            }
        }
        #[cfg(hv_hvf)]
        if let Some(lib64) = &gpu_lib64
            && let Some(emulator_dir) = lib64.parent()
        {
            let (choice, _) = renderer_driver(opts.gpu.as_deref(), avd.get("hw.gpu.mode"), Some(lib64), missing_libraries);
            if choice.guest_fallback {
                eprintln!("{}", emu_avd::gpu::GUEST_FALLBACK_NOTICE);
            }
            if let Some(n) = choice.notice {
                eprintln!("{n}");
            }
            let icd = match choice.backend {
                emu_avd::gpu::Backend::SwiftShader => emu_gfxstream::Icd::SwiftShader,
                emu_avd::gpu::Backend::Lavapipe => emu_gfxstream::Icd::Lavapipe,
                // The host GPU (MoltenVK, or KosmicKrisp for an API 35 UI on Skia GL on the
                // guest's ANGLE) unless MoltenVK fails on this machine; then software.
                _ => match crate::vkprobe::moltenvk(lib64) {
                    crate::vkprobe::Verdict::Pass => {
                        let asked = std::env::var("ANDROID_EMU_VK_ICD").ok();
                        let kosmickrisp = emu_gfxstream::Icd::KosmicKrisp.ships_in(lib64);
                        let picked = host_gpu_icd(avd, &guest_egl(avd), kosmickrisp, asked.as_deref());
                        let (icd, notice) = checked_host_icd(picked, || crate::vkprobe::kosmickrisp(lib64));
                        if let Some(n) = notice {
                            eprintln!("{n}");
                        } else if icd == emu_gfxstream::Icd::KosmicKrisp && opts.verbose && asked.is_none() {
                            eprintln!("{KOSMICKRISP_NOTICE}");
                        }
                        icd
                    }
                    crate::vkprobe::Verdict::Fail => {
                        eprintln!("emu: MoltenVK unavailable here; using lavapipe (software Vulkan)");
                        emu_gfxstream::Icd::Lavapipe
                    }
                    crate::vkprobe::Verdict::Died(why) | crate::vkprobe::Verdict::Unclear(why) => {
                        eprintln!("emu: MoltenVK's probe {why}; using lavapipe (software Vulkan) for this boot");
                        emu_gfxstream::Icd::Lavapipe
                    }
                },
            };
            // The launcher directory is the parent of lib64: the SDK's `emulator/` or
            // `<sdk>/simee/renderer/<revision>/`; gfxstream finds `lib64/vulkan` and
            // `lib64/gles_*` under it.
            emu_gfxstream::link_beside_exe(lib64);
            let without_gl = emu_vmm::runs_without_gl(guest_on_angle(avd), lib64);
            if let Some(platform) = host_angle(avd.api_level(), first_boot, without_gl) {
                if opts.verbose && std::env::var_os("ANGLE_DEFAULT_PLATFORM").is_none() {
                    let why = if without_gl { "the renderer runs without GL" } else { "API 29 first boot" };
                    eprintln!("emu: {why}: host GLES is ANGLE on {platform} (ANGLE_DEFAULT_PLATFORM=metal overrides)");
                }
                emu_gfxstream::prefer_angle_platform(platform);
            }
            // gfxstream gets the driver chosen here whatever ANDROID_EMU_VK_ICD said; a user's
            // value is reported honored or overridden.
            for n in emu_gfxstream::configure_environment(emulator_dir, icd) {
                eprintln!("{n}");
            }
        }
        // KVM and simee's own arm64 CPU: software Vulkan from the renderer's own `lib64`, or with `-gpu host` the host's driver once
        // a probe has drawn on it. The fork's overlay brings lavapipe alone; its loader, X11 and xcb are the host's (docs/android.md
        // "Linux hosts with KVM").
        #[cfg(hv_kvm)]
        if let Some(lib64) = &gpu_lib64
            && let Some(emulator_dir) = lib64.parent()
        {
            let drawing = linux_drawing(opts.gpu.as_deref(), avd.get("hw.gpu.mode"), lib64, crate::hostgpu::probe);
            if drawing.choice.guest_fallback {
                eprintln!("{}", emu_avd::gpu::GUEST_FALLBACK_NOTICE);
            }
            for n in drawing.notices.iter().cloned().chain(drawing.configure(emulator_dir)) {
                eprintln!("{n}");
            }
        }
        // `-sensors-on-change` relies on the HAL replaying continuous sensors (API 31+).
        let (sensor_feed, notice) = emu_vmm::pipe::sensors::Feed::for_image(opts.sensors_on_change, avd.api_level());
        if let Some(n) = notice {
            eprintln!("{n}");
        }
        let display = gpu_lib64.as_ref().map(|_| std::sync::Arc::new(emu_vmm::display::FrameStore::default()));
        // The frame monitor's long frames are judged against the panel the guest paces to.
        if let Some(d) = &display {
            d.set_vsync_hz(f64::from(avd.vsync_hz()));
        }
        let watch = display.clone().filter(|_| follows_rotation(avd));
        let logcat =
            logcat_sink(opts, watch).with_context(|| format!("opening -logcat-output {}", opts.logcat_output.as_deref().unwrap_or("")))?;
        let (bt_netsim, radio) = join_netsim(avd, opts, &dir).unzip();
        Ok(Instance {
            avd: avd.clone(),
            console_port,
            adb_port,
            instance_id: opts.instance_id.clone(),
            display,
            gpu_lib64,
            inputs: Default::default(),
            sensors: std::sync::Arc::new(emu_vmm::pipe::sensors::Sensors::new(avd.sensor_mask()).with_feed(sensor_feed)),
            clipboard: Default::default(),
            fingerprint: Default::default(),
            gps: Default::default(),
            battery: Default::default(),
            clock: Default::default(),
            profiler: Default::default(),
            disk_waits: Default::default(),
            telephony: std::sync::Arc::new(emu_vmm::telephony::Telephony::with_setup(modem_setup(opts))),
            bt_netsim,
            ble: std::sync::Arc::new(emu_vmm::bt::ble::Ble::new(radio)),
            network: std::sync::Arc::new(std::sync::Mutex::new(opts.network)),
            nat_flows: std::sync::Arc::new(std::sync::Mutex::new(nat_flows(opts)?)),
            redirects: std::sync::Arc::default(),
            audio_tap: Default::default(),
            audio_inject: Default::default(),
            booted: Default::default(),
            xr: is_xr(avd).then(Default::default),
            car: avd.is_car().then(Default::default),
            balloon: (cfg!(hv) && opts.balloon).then(Default::default),
            adb: std::sync::Arc::new(adb),
            console_in: opts.shell.then(Default::default),
            _lock: lock,
            _disk_locks: disk_locks,
            _port_claim: port_claim,
            console_log,
            logcat,
            first_boot_key,
            new_disks: if cloned {
                crate::first_boot::NewDisks::cloned(opts.disk_cache, new_disks, dir.join(emu_avd::golden_clone::MARK))
            } else {
                crate::first_boot::NewDisks::new(opts.disk_cache, new_disks)
            },
        })
    }

    pub fn plan(&self, opts: &Opts) -> BootPlan {
        // The first boot that authorizes the host's adb key is a debug boot until the key is in.
        let debug = opts.debug_boot || self.first_boot_key.as_ref().is_some_and(|f| f.pending());
        let mut plan = BootPlan::with_debug_boot(&self.avd, opts, self.gpu_lib64.clone(), debug);
        for (k, v) in &mut plan.boot_props {
            if k == WIFI_MAC_PREFIX {
                *v = self.console_port.to_string();
            }
        }
        plan
    }

    /// The GPU this boot gets, if any (`emu_vmm::start_renderer` takes it early, `run` again).
    #[cfg(boots)]
    pub fn gpu_spec(&self, opts: &Opts) -> Option<emu_vmm::GpuSpec> {
        self.gpu_lib64.as_ref().zip(self.display.as_ref()).map(|(lib64, display)| emu_vmm::GpuSpec {
            lib64: lib64.clone(),
            width: self.avd.lcd().0,
            height: self.avd.lcd().1,
            verbose: opts.verbose,
            display: display.clone(),
            vulkan_only: guest_on_angle(&self.avd),
            virtual_queue: cfg!(soft) && guest_on_angle(&self.avd)
                || virtual_queue(&guest_egl(&self.avd), AngleImage::of(&self.avd, HostClass::HOST)),
            // Their GLES encoder's transport (see `pipe_gles`).
            pipe_gles: pipe_gles(&self.avd),
            #[cfg(not(soft))]
            image_features: image_renderer_features(&self.avd),
            #[cfg(soft)]
            image_features: software_renderer_features(&self.avd, software_vendor_fixed(&self.plan(opts))),
            features_off: image_renderer_features_off(&self.avd),
            pinned_features: opts.renderer_features.clone(),
            vulkan_maps: emu_vmm::VulkanMaps::of_api(self.avd.api_level()),
            metal_present: opts.metal_present,
            vsync_hz: self.avd.vsync_hz(),
            pages: blob_pages(&self.avd),
        })
    }

    /// `launched`: when the process started, for `-verbose` launch timings.
    #[cfg(hv)]
    pub fn machine_config(&self, opts: &Opts, launched: std::time::Instant) -> Result<emu_vmm::MachineConfig> {
        self.config_on(false, opts, launched)
    }

    /// The same for simee's own x86 board, on `cpu`.
    #[cfg(soft)]
    pub fn x86_config(&self, opts: &Opts, launched: std::time::Instant, cpu: emu_vmm::hv::x86::Cpu) -> Result<emu_vmm::MachineConfig> {
        self.config_on(cpu != emu_vmm::hv::x86::Cpu::Kvm, opts, launched)
    }

    /// Says on stderr when the image's videos won't play on this boot ([`video_gap`]).
    #[cfg(soft)]
    fn warn_no_video(&self, plan: &BootPlan) {
        let gap = video_gap(
            self.avd.api_level(),
            AngleImage::of(&self.avd, HostClass::HOST),
            software_vendor_fixed(plan),
            system_is_ephemeral(plan),
        );
        if let Some(gap) = gap.filter(|_| self.gpu_lib64.is_some()) {
            eprintln!("emu: {gap}");
        }
    }

    /// The machine for a guest whose CPU is the host's, or software (`emulated`).
    #[cfg(boots)]
    fn config_on(&self, emulated: bool, opts: &Opts, launched: std::time::Instant) -> Result<emu_vmm::MachineConfig> {
        self.new_disks.watch();
        let mut plan = self.plan(opts);
        let var = timeouts_var();
        let times = if arm_cpu_is_emulated()? {
            emu_avd::slow_guest::interpreted(var.as_deref())
        } else {
            emu_avd::slow_guest::multiplier(var.as_deref(), emulated)
        };
        plan.stretch_timeouts(times.map_err(anyhow::Error::msg)?, "");
        if arm_cpu_is_emulated()? {
            plan.trim_boot(trims_var().as_deref()).map_err(anyhow::Error::msg)?;
        }
        // Only simee's own x86-64 CPU is emulated: every other guest's heap is the image's.
        if emulated {
            plan.larger_heap(java_heap_var().as_deref()).map_err(anyhow::Error::msg)?;
        }
        if let Some(missing) = plan.missing().first() {
            bail!("missing {}", missing.display());
        }
        for d in &plan.disks {
            if !d.file().is_file() {
                bail!("missing disk image {}", d.file().display());
            }
        }
        plan.warn_unpatched();
        #[cfg(soft)]
        self.warn_no_video(&plan);
        #[cfg(soft)]
        let sleeps = !emulated
            && plan.sleep_in_waits(&self.avd, std::env::var(emu_avd::vendor_fix::WAITS_ENV).ok().as_deref()).map_err(anyhow::Error::msg)?;
        plan.fill_extension_lists(&self.avd);
        // Without a stream the service has nothing to write.
        let log_port = self.logcat.is_some()
            && plan.log_through_a_port(&self.avd, std::env::var(emu_avd::log_port::ENV).ok().as_deref()).map_err(anyhow::Error::msg)?;
        if hda_ignores_host_audio(plan.hda, opts) {
            eprintln!(
                "emu: -allow-host-audio: host microphone capture isn't implemented on the Intel HDA card; the guest records injected audio or silence"
            );
        }
        let initrd = plan.initrd()?;
        let log = self.console_log.try_clone().context("console.log")?;
        let console: Box<dyn Write + Send> =
            if opts.show_kernel || opts.shell { Box::new(Tee(std::io::stdout(), log)) } else { Box::new(log) };
        let logcat = self.logcat.clone();

        if plan.may_suspend {
            self.clock.allow_sleep();
        }
        Ok(emu_vmm::MachineConfig {
            cpus: plan.cpus,
            api_level: self.avd.api_level(),
            ram_bytes: plan.ram_bytes,
            kernel: plan.kernel,
            // Inflated gzip kernels, beside vkprobe's verdicts.
            kernel_cache: sim_core::dirs::cache_dir(),
            initrd: Some(initrd),
            cmdline: plan.cmdline,
            disks: plan.disks,
            disk_fsync: self.new_disks.flushes(),
            disk_waits: self.disk_waits.clone(),
            rng: true,
            balloon: self.balloon.clone(),
            ram_advice: emu_hvf::RamAdvice { hugepage: plan.huge_pages, mergeable: opts.ksm },
            adb: Some(self.adb.clone()),
            gpu: self.gpu_spec(opts),
            boot_props: plan.boot_props,
            input: Some((self.avd.lcd().0, self.avd.lcd().1)),
            touch_screen: plan.touch_screen,
            touchpad: plan.touchpad,
            stylus: plan.stylus,
            dual_mode_mouse: plan.dual_mode_mouse,
            xr: self.xr.clone(),
            sensors: self.sensors.clone(),
            clipboard: self.clipboard.clone(),
            fingerprint: self.fingerprint.clone(),
            gps: self.gps.clone(),
            battery: self.battery.clone(),
            clock: self.clock.clone(),
            profiler: self.profiler.clone(),
            telephony: self.telephony.clone(),
            bt_netsim: self.bt_netsim.clone(),
            uwb_serial: self.avd.uwb_serial_port(),
            network: self.network.clone(),
            nat_flows: self.nat_flows.clone(),
            redirects: self.redirects.clone(),
            sdk_socket: Some(emu_avd::sdk_socket(&self.avd.dir)),
            net_segment: opts.net_segment.clone(),
            ethernet: !(opts.no_ethernet && plan.wifi && self.avd.profile().kind.form_factor == sim_core::form_factor::FormFactor::Tv),
            wifi: plan.wifi,
            car: self.car.clone(),
            sound: plan.sound.then_some(emu_vmm::audio::Options {
                output: !opts.no_audio,
                input: opts.allow_host_audio && !opts.no_audio,
                verbose: opts.verbose,
            }),
            hda: plan.hda.then_some(emu_vmm::audio::Options {
                output: !opts.no_audio,
                input: opts.allow_host_audio && !opts.no_audio,
                verbose: opts.verbose,
            }),
            sound_tap: self.audio_tap.clone(),
            sound_inject: self.audio_inject.clone(),
            on_guest_event: {
                let started = std::time::Instant::now();
                let verbose = opts.verbose;
                // This boot is the debug one of a first boot that authorizes the host's key: its
                // completion starts that, and `boot completed` waits for the normal boot after it.
                if let Some(f) = &self.first_boot_key {
                    f.boot_built();
                }
                let authorize = self.first_boot_key.clone().filter(|f| f.pending());
                let serial = format!("emulator-{}", self.console_port);
                let booted = self.booted.clone();
                let new_disks = self.new_disks.clone();
                let adb = self.delay_adb(opts);
                let locale = crate::locale::AtBoot::new(&self.avd, &opts.guest.locale, self.console_port);
                let refresh_rate = crate::refresh_rate::at_boot(&self.avd, plan.unmodified.is_some(), self.console_port);
                Some(std::sync::Arc::new(move |event: &str| {
                    if event == "bootcomplete" {
                        new_disks.boot_completed();
                        // `-delay-adb`: held clients go to adbd now (the first-boot key push
                        // below needs adb too).
                        if let Some(adb) = &adb {
                            adb.open();
                        }
                        if let Some(a) = &authorize {
                            let _ = a.on_boot_completed(serial.clone(), started.elapsed());
                            return;
                        }
                        booted.store(true, std::sync::atomic::Ordering::Release);
                        #[cfg(soft)]
                        if sleeps && let Err(e) = emu_vmm::hv::set_halt_poll(std::time::Duration::ZERO) {
                            eprintln!("emu: the host still polls for halted vCPUs, which costs CPU while Android draws: {e}");
                        }
                        // On stdout, like the launch line: tools can watch for it.
                        println!("emu: boot completed in {:.1}s", started.elapsed().as_secs_f64());
                        // A second on, when the boot's last threads are done (#6433).
                        if let Err(e) = emu_hvf::host::trim_heap_later(std::time::Duration::from_secs(1), verbose) {
                            eprintln!("emu: the memory the boot freed stays with emu: {e}");
                        }
                        for change in [&locale, &refresh_rate].into_iter().flatten() {
                            change.change();
                        }
                        // What the boot cost the vCPUs (scripts/android-bench.sh reads vcpu0's).
                        if let Some(exits) = emu_vmm::exit_counts().filter(|_| verbose) {
                            for line in crate::exit_lines(&exits) {
                                eprintln!("emu: at boot completed:{line}");
                            }
                        }
                    }
                }))
            },
            on_input: {
                let slot = self.inputs.clone();
                Some(std::sync::Arc::new(move |i| *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(i)))
            },
            console,
            console_in: self.console_in.clone(),
            logcat,
            log_port: log_port.then_some(emu_avd::log_port::PORT),
            launched: opts.verbose.then_some(launched),
        })
    }
}

/// The Vulkan driver a boot of `avd` draws on with the renderer in `lib64` ([`pick::gpu`]), and a line about what was passed over.
/// `missing` names the libraries of simee's lavapipe that this host lacks.
#[cfg_attr(not(boots), allow(dead_code))]
fn renderer_driver(
    flag: Option<&str>,
    config: Option<&str>,
    lib64: Option<&Path>,
    missing: impl FnOnce(&Path) -> Vec<String>,
) -> (emu_avd::gpu::GpuChoice, Option<String>) {
    let own = lib64.filter(|l| emu_sdk::fork::lavapipe_in(l).is_some());
    let drivers = pick::Drivers { own_lavapipe: own.is_some(), swiftshader: lib64.is_some_and(emu_sdk::fork::swiftshader_in) };
    pick::gpu(HostClass::HOST, flag, config, drivers, || own.map(|l| missing(&l.join(emu_sdk::fork::LVP_LIBRARY))).unwrap_or_default())
}

/// What a boot on Linux draws on: the driver [`renderer_driver`] picks, or the host's GPU when `-gpu host` asked for it and its probe
/// drew on one.
#[cfg(all(boots, target_os = "linux"))]
struct LinuxDrawing {
    /// The driver, which is the software one that runs when the GPU was asked for and can't draw.
    choice: emu_avd::gpu::GpuChoice,
    /// What to say before the boot: what was passed over, and why the GPU isn't used.
    notices: Vec<String>,
    /// What [`renderer_driver`] passed over, which is a lavapipe that this host lacks the libraries of when it is the choice.
    #[cfg_attr(not(soft), allow(dead_code))]
    passed_over: Option<String>,
    /// The host's GPU, when it draws.
    host: Option<emu_gfxstream::device::Device>,
}

#[cfg(all(boots, target_os = "linux"))]
impl LinuxDrawing {
    /// Why lavapipe can't run, when it is the choice and was named (by `named`: the flag or the AVD's mode).
    #[cfg(soft)]
    fn lavapipe_missing(&self, named: bool) -> Option<&str> {
        self.passed_over.as_deref().filter(|_| named && self.choice.backend == emu_avd::gpu::Backend::Lavapipe)
    }

    /// Points gfxstream at the driver: the loader's own for the GPU, else the renderer's lavapipe or SwiftShader. Returns what to say.
    /// Call before threads that read the environment exist.
    #[cfg(hv_kvm)]
    fn configure(&self, emulator_dir: &Path) -> Vec<String> {
        use emu_avd::gpu::Backend;
        match (&self.host, self.choice.backend) {
            (Some(_), _) => emu_gfxstream::configure_host_gpu(emulator_dir),
            (None, Backend::SwiftShader) => emu_gfxstream::configure_environment(emulator_dir, emu_gfxstream::Icd::SwiftShader),
            (None, _) => emu_gfxstream::configure_environment(emulator_dir, emu_gfxstream::Icd::Lavapipe),
        }
    }
}

/// [`renderer_driver`] for a Linux boot, and for `-gpu host` (by name: `auto` never goes to the GPU) what `probe` says of the host's
/// driver on the renderer in `lib64`. A GPU that can't draw runs what the default would, and the notice says why.
#[cfg(all(boots, target_os = "linux"))]
fn linux_drawing(
    flag: Option<&str>,
    config: Option<&str>,
    lib64: &Path,
    probe: impl FnOnce(&Path) -> Result<emu_gfxstream::device::Device, String>,
) -> LinuxDrawing {
    let (choice, passed_over) = renderer_driver(flag, config, Some(lib64), missing_libraries);
    if choice.backend != emu_avd::gpu::Backend::Host {
        let notices = passed_over.iter().cloned().chain(choice.notice.map(str::to_owned)).collect();
        return LinuxDrawing { choice, notices, passed_over, host: None };
    }
    match probe(lib64) {
        Ok(device) => LinuxDrawing { choice, notices: vec![crate::hostgpu::announce(&device)], passed_over: None, host: Some(device) },
        Err(why) => {
            let (choice, passed_over) = renderer_driver(None, None, Some(lib64), missing_libraries);
            let software = choice.backend.name();
            let notices = std::iter::once(emu_avd::gpu::host_fallback_notice(&why, software)).chain(passed_over.clone()).collect();
            LinuxDrawing { choice, notices, passed_over, host: None }
        }
    }
}

/// What `ldd` says this host lacks of `library`'s dependencies; nothing where it can't be asked, and the loader then says so itself.
#[cfg_attr(not(boots), allow(dead_code))]
fn missing_libraries(library: &Path) -> Vec<String> {
    pick::missing_libraries(library).unwrap_or_default()
}

/// `-dry-run`'s line about the Vulkan driver the renderer in `lib64` draws on, for `opts` and the AVD's config; `doctor`'s recommended
/// `gpu` is the same name ([`emu_avd::gpu::Backend::name`]).
pub fn vulkan_line(avd: &Avd, opts: &Opts, lib64: &Path) -> String {
    if let Some(manifest) = &opts.gpu_driver {
        return manifest.display().to_string();
    }
    // `-gpu host` on Linux asks the host's driver now, as the boot would.
    #[cfg(all(boots, target_os = "linux"))]
    if renderer_driver(opts.gpu.as_deref(), avd.get("hw.gpu.mode"), Some(lib64), missing_libraries).0.backend == emu_avd::gpu::Backend::Host
    {
        let drawing = linux_drawing(opts.gpu.as_deref(), avd.get("hw.gpu.mode"), lib64, crate::hostgpu::probe);
        let said = drawing.notices.first().map(|n| n.trim_start_matches("emu: ").to_owned());
        return match drawing.host {
            Some(device) => format!("host ({device})"),
            None => format!("{} ({})", drawing.choice.backend.name(), said.unwrap_or_default()),
        };
    }
    let (choice, passed_over) = renderer_driver(opts.gpu.as_deref(), avd.get("hw.gpu.mode"), Some(lib64), missing_libraries);
    let name = choice.backend.name();
    match passed_over {
        Some(why) => format!("{name} ({})", why.trim_start_matches("emu: ")),
        None => name.to_owned(),
    }
}

/// The software board's Vulkan driver for a resolved mode: lavapipe for lavapipe; anything else,
/// the host backend included (nothing drives a host GPU here), runs SwiftShader.
#[cfg(soft)]
fn soft_icd(backend: emu_avd::gpu::Backend) -> emu_gfxstream::Icd {
    match backend {
        emu_avd::gpu::Backend::Lavapipe => emu_gfxstream::Icd::Lavapipe,
        _ => emu_gfxstream::Icd::SwiftShader,
    }
}

/// What [`Instance::soft_driver`] picks.
#[cfg(soft)]
enum SoftDriver {
    Ours(emu_gfxstream::Icd),
    /// The host's own Vulkan driver (`-gpu host`), which a probe drew on.
    Host,
    /// A driver manifest, by path.
    Named(PathBuf),
}

#[cfg(soft)]
impl Instance {
    /// An x86_64 host runs only x86_64 images.
    pub fn refuse_arm64_image(&self) -> Result<()> {
        if !self.avd.is_x86_64() {
            bail!(
                "{}: this host runs x86_64 images, on an x86 board; this AVD's image is arm64 (create one from an x86_64 image)",
                self.avd.name
            );
        }
        Ok(())
    }

    /// The Vulkan driver of the x86 board's renderer: simee's lavapipe where it is installed and
    /// loads ([`renderer_driver`]), else SwiftShader; or the one `-gpu-driver` names. Says what it passed
    /// over, and why.
    fn soft_driver(&self, opts: &Opts) -> Result<SoftDriver> {
        let lib64 = self.gpu_lib64.as_deref().context("no renderer")?;
        let config = self.avd.get("hw.gpu.mode");
        if let Some(manifest) = &opts.gpu_driver {
            // It replaces the choice, so a lavapipe that can't load, or a GPU, is moot.
            if renderer_driver(opts.gpu.as_deref(), config, Some(lib64), missing_libraries).0.guest_fallback {
                eprintln!("{}", emu_avd::gpu::GUEST_FALLBACK_NOTICE);
            }
            return Ok(SoftDriver::Named(manifest.clone()));
        }
        let drawing = linux_drawing(opts.gpu.as_deref(), config, lib64, crate::hostgpu::probe);
        // Lavapipe by name on a host that can't load it: say so now, not from inside the renderer.
        if let Some(why) = drawing.lavapipe_missing(opts.gpu.is_some() || config.is_some()) {
            bail!("{}", why.trim_start_matches("emu: "));
        }
        if drawing.choice.guest_fallback {
            eprintln!("{}", emu_avd::gpu::GUEST_FALLBACK_NOTICE);
        }
        for n in &drawing.notices {
            eprintln!("{n}");
        }
        Ok(if drawing.host.is_some() { SoftDriver::Host } else { SoftDriver::Ours(soft_icd(drawing.choice.backend)) })
    }

    /// Begins the renderer's init for simee's own x86 board, in this process and off the boot path
    /// (`emu_vmm::start_renderer`); nothing without a renderer.
    pub fn start_native_renderer(&self, opts: &Opts) -> Result<()> {
        let Some(spec) = self.gpu_spec(opts) else { return Ok(()) };
        let dir = spec.lib64.parent().with_context(|| format!("{} has no parent", spec.lib64.display()))?;
        let notices = match self.soft_driver(opts)? {
            SoftDriver::Named(manifest) => emu_gfxstream::configure_named_driver(dir, &manifest),
            SoftDriver::Ours(icd) => emu_gfxstream::configure_environment(dir, icd),
            SoftDriver::Host => emu_gfxstream::configure_host_gpu(dir),
        };
        for n in notices {
            eprintln!("{n}");
        }
        emu_vmm::start_renderer(spec);
        Ok(())
    }
}

/// Claims console port `port` for this process: its lock file, held until the returned file is
/// dropped or the process exits. None when another simee instance holds it.
#[cfg_attr(not(boots), allow(dead_code))]
pub fn claim_port(dir: &Path, port: u16) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    let f = std::fs::File::create(dir.join(format!("{port}.lock"))).ok()?;
    f.try_lock().ok().map(|()| f)
}

/// The first even console port in `range` this process could claim whose console and adb
/// ports are free (`free`), with its claim. Instances launched together used to race between
/// probing a pair free and binding it (both picked the same pair, one then failed); the claim is
/// taken before the probe and kept, so two simee instances never pick one pair. A stock
/// emulator doesn't take claims, so the bind probe still keeps clear of the ones it holds.
#[cfg_attr(not(boots), allow(dead_code))]
pub fn pick_port(dir: &Path, range: std::ops::RangeInclusive<u16>, free: impl Fn(u16) -> bool) -> Option<(u16, std::fs::File)> {
    range.step_by(2).find_map(|p| {
        let claim = claim_port(dir, p)?;
        (free(p) && free(p + 1)).then_some((p, claim))
    })
}

#[cfg(boots)]
fn port_free(p: u16) -> bool {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, p)).is_ok()
}

/// The console port of this boot, `-port`'s or a free one, with its claim (hold it for the life of the
/// process). `dir`: the AVD's state directory.
#[cfg(boots)]
pub fn claim_ports(opts: &Opts, dir: &Path) -> Result<(u16, File)> {
    // `<run dir>/ports/<port>.lock` (`emu_avd::port_lock_dir`), which launchers (sim-android's
    // allocator) also look at.
    let lock_dir = emu_avd::port_lock_dir().unwrap_or_else(|| dir.join("ports"));
    match opts.port {
        // An explicit port is claimed too: a second simee given the same one fails here,
        // clearly, instead of when it binds. Launchers match the message to try another pair.
        Some(p) => Ok((p, claim_port(&lock_dir, p).with_context(|| format!("console port {p} {}", emu_avd::PORT_TAKEN))?)),
        None => {
            let range = emu_avd::emu_ports().map_err(|e| anyhow::anyhow!(e))?;
            pick_port(&lock_dir, range.clone(), port_free).with_context(|| {
                format!("no free console/adb port pair in {}..{} ({} sets the range)", range.start(), range.end(), emu_avd::PORTS_VAR)
            })
        }
    }
}

#[cfg(boots)]
/// Creates `image` as a sparse, empty ext4 filesystem of `size` bytes.
fn create_userdata(image: &std::path::Path, size: u64) -> Result<()> {
    let mut uuid = [0u8; 16];
    sim_core::entropy::fill(&mut uuid).context("reading random bytes from the OS")?;
    uuid[6] = (uuid[6] & 0x0F) | 0x40; // RFC 4122 version 4 (random)
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    // A file that appeared since (another emu, a script) is someone else's: refused, never removed.
    let file =
        File::options().read(true).write(true).create_new(true).open(image).with_context(|| format!("creating {}", image.display()))?;
    emu_ext4::format(&file, size, "userdata", uuid).with_context(|| format!("formatting {} as ext4", image.display())).inspect_err(|_| {
        // Only the file this call created is removed.
        let _ = std::fs::remove_file(image);
    })
}

#[cfg(boots)]
struct Tee<A, B>(A, B);

#[cfg(boots)]
impl<A: Write, B: Write> Write for Tee<A, B> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write_all(buf)?;
        self.1.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()?;
        self.1.flush()
    }
}

/// `-logcat-output FILE` rolls over to `FILE.1` past this size, so a long-lived device keeps at
/// most twice this on disk.
pub const LOGCAT_ROTATE_BYTES: u64 = 4 << 20;

/// Guest buffers logcat's spool holds while its writer is behind (each one hvc1 buffer, up to a
/// page); beyond that output is dropped and counted rather than stalling the console worker.
const LOGCAT_SPOOL_DEPTH: usize = 1024;

/// How long an exit waits for logcat's writer to finish its queue ([`flush_output`]): a writer
/// stuck on a pipe nobody reads doesn't hold the exit up longer. A regular file's drain isn't
/// bounded by it: the exit writes the queue itself, after at most the one chunk the writer thread
/// is in (`Spool::drained_inline`), and loses none of it.
pub const LOGCAT_DRAIN_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Before an `_exit`: logcat's queued output written ([`LOGCAT_DRAIN_LIMIT`] at most to stdout or
/// a FIFO; a tail it didn't reach is said on stderr), then stdout and stderr flushed. A writer that didn't catch up
/// may be stuck inside a write to stdout (`-logcat` into a pipe nobody reads), holding its lock,
/// so stdout is left as it is then: its own lines end in newlines, which already flushed them.
/// A `forced` exit (the guest may still be logging) never flushes stdout: the writer can be
/// stuck in a chunk sent after the drain looked, and a forced exit must not wait on that lock.
#[cfg_attr(not(boots), allow(dead_code))]
pub fn flush_output(logcat: Option<&emu_vmm::virtio::console::Spool>, forced: bool) {
    use std::io::Write as _;
    flush_output_with(logcat, forced, LOGCAT_DRAIN_LIMIT, || {
        let _ = std::io::stdout().flush();
    });
}

/// [`flush_output`] with the drain bound and the stdout flush injected, so a test can see whether
/// the flush was asked for, and wait out a host too loaded to run the writer within the real bound.
fn flush_output_with(
    logcat: Option<&emu_vmm::virtio::console::Spool>,
    forced: bool,
    bound: std::time::Duration,
    flush_stdout: impl FnOnce(),
) {
    use std::io::Write as _;
    if logcat.is_none_or(|spool| spool.drain(bound)) {
        if !forced {
            flush_stdout();
        }
    } else {
        eprintln!("emu: logcat's output was still behind after {} ms; its queued tail is lost", bound.as_millis());
    }
    let _ = std::io::stderr().flush();
}

/// Where logcat's stream goes for this process: `-logcat-output`'s file (rotated), stdout with
/// `-logcat` alone, and `watch`, the display that turns as the guest's log says it rotated
/// ([`rotation_watch`]); nowhere without either. The user's output is behind a spool, which
/// drops output when its writer falls behind; the watch reads every chunk inline, before the
/// spool's queue, on the thread that hands it the guest's log (the console worker), so it never
/// misses a rotation line.
#[cfg_attr(not(boots), allow(dead_code))]
pub fn logcat_sink(
    opts: &Opts,
    watch: Option<std::sync::Arc<emu_vmm::display::FrameStore>>,
) -> std::io::Result<Option<emu_vmm::virtio::console::Spool>> {
    use emu_vmm::virtio::console::Spool;
    // A regular file's writes don't block for long, so an exit's drain may write its queue itself
    // rather than wait on the writer thread's turn (#1592); stdout or a FIFO may be a pipe nobody
    // reads, where the exit would be stuck in the write.
    let (out, file): (Option<Box<dyn std::io::Write + Send>>, bool) = match (&opts.logcat_output, &opts.logcat) {
        (Some(path), _) => {
            let out = RotatingFile::create(Path::new(path), LOGCAT_ROTATE_BYTES)?;
            let file = out.file.metadata()?.is_file();
            (Some(Box::new(out)), file)
        }
        (None, Some(_)) => (Some(Box::new(std::io::stdout())), false),
        (None, None) => (None, false),
    };
    let spool = |out| Spool::new("logcat-out", out, LOGCAT_SPOOL_DEPTH).map(|s| if file { s.drained_inline() } else { s });
    Ok(match (out, watch) {
        (None, None) => None,
        (None, Some(display)) => Some(Spool::tap_only(rotation_watch(display))),
        // Nothing but the user's: as they asked, untouched.
        (Some(out), None) => Some(spool(out)?),
        // The guest also logs the tags emu reads for itself; the user's output drops them.
        (Some(out), Some(display)) => {
            let filter = sim_core::logcat::Filter::parse(user_logcat_filter(opts));
            let out = Box::new(UserLines { out, filter, lines: Lines::default() });
            Some(spool(out)?.with_tap(rotation_watch(display)))
        }
    })
}

/// Reads the guest's logcat stream a line at a time: a line that reports the display's rotation
/// ([`sim_core::rotation::guest_layout`]) turns `display`'s frames and touches to match, and
/// the size it reports lets a fold's view wait for the guest ([`FrameStore::request_view`]). Cheap
/// enough to run inline: a line is copied once and its tag compared.
///
/// [`FrameStore::request_view`]: emu_vmm::display::FrameStore::request_view
fn rotation_watch(display: std::sync::Arc<emu_vmm::display::FrameStore>) -> emu_vmm::virtio::console::Tap {
    display.follow_guest();
    let mut lines = Lines::default();
    Box::new(move |buf| {
        lines
            .feed(buf, |line| {
                let line = String::from_utf8_lossy(line);
                if let Some(layout) = sim_core::rotation::guest_layout(&line) {
                    display.guest_layout(layout);
                } else if let Some(transition) = sim_core::rotation::guest_transition(&line) {
                    display.guest_transition(transition);
                }
                Ok(())
            })
            .unwrap_or(())
    })
}

/// The lines of the guest's log the user's filter shows, passed on to `out` (the tags emu added
/// for itself aren't, unless the user's filter shows them too).
struct UserLines {
    out: Box<dyn std::io::Write + Send>,
    filter: sim_core::logcat::Filter,
    lines: Lines,
}

impl std::io::Write for UserLines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (out, filter) = (&mut self.out, &self.filter);
        self.lines.feed(buf, |line| if filter.passes(String::from_utf8_lossy(line).trim_end()) { out.write_all(line) } else { Ok(()) })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// A byte stream cut into lines.
#[derive(Default)]
struct Lines(Vec<u8>);

/// A line longer than this is taken as it is (logcat's own limit is about 4 KB a message).
const LOGCAT_LINE_MAX: usize = 16 << 10;

impl Lines {
    /// Hands each line `buf` completes to `line`, with its end. A line is done with even when
    /// `line` fails (a full disk loses it, nothing more); the first failure is returned.
    fn feed(&mut self, buf: &[u8], mut line: impl FnMut(&[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
        for piece in buf.split_inclusive(|b| *b == b'\n') {
            self.0.extend_from_slice(piece);
            if piece.ends_with(b"\n") || self.0.len() >= LOGCAT_LINE_MAX {
                let done = line(&self.0);
                self.0.clear();
                done?;
            }
        }
        Ok(())
    }
}

/// A log file that, before a write would take it past `cap` bytes, is renamed to `<path>.1`
/// (replacing the previous one) and started again.
pub struct RotatingFile {
    path: PathBuf,
    file: std::fs::File,
    len: u64,
    cap: u64,
}

impl RotatingFile {
    /// Creates (truncates) `path`.
    pub fn create(path: &Path, cap: u64) -> std::io::Result<RotatingFile> {
        let file = std::fs::File::create(path)?;
        Ok(RotatingFile { path: path.to_owned(), file, len: 0, cap })
    }

    fn rotated(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".1");
        PathBuf::from(p)
    }
}

impl std::io::Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.len > 0 && self.len + buf.len() as u64 > self.cap {
            std::io::Write::flush(&mut self.file)?;
            std::fs::rename(&self.path, self.rotated())?;
            self.file = std::fs::File::create(&self.path)?;
            self.len = 0;
        }
        std::io::Write::write_all(&mut self.file, buf)?;
        self.len += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.file)
    }
}

/// Why a boot has no graphics although a renderer may be installed ([`host_gl_missing`]).
#[cfg(boots)]
const NO_HOST_GL: &str = "this image draws with the host's GL, which simee has none of on arm64 Linux (#2239); booting without \
     graphics (-no-renderer), so Android stops short of sys.boot_completed: its hwcomposer needs the renderer (#2270)";

/// Why a boot with no renderer installed has no graphics, and the fix.
#[cfg(boots)]
const NO_RENDERER_SDK: &str = "no gfxstream renderer in the SDK (emulator/lib64 or simee/renderer); booting without \
     graphics (-no-renderer), so Android stops short of sys.boot_completed: its hwcomposer needs the renderer. Install it with \
     emu -provision-renderer";

/// Refuses a boot that can't reach `sys.boot_completed` for want of the renderer
/// ([`emu_avd::gpu::renderer_gap`]), whose renderer isn't the one `SIMEE_RENDERER_SOURCE` names, or
/// whose renderer can't share the memory a software driver needs ([`emu_avd::gpu::shared_memory_gap`]),
/// before anything is created, unless `-no-renderer` asks for one that stops short (#2363). The
/// error is the last line launchers show.
#[cfg(boots)]
pub fn refuse_without_renderer(avd: &Avd, opts: &Opts) -> Result<()> {
    if opts.no_renderer {
        return Ok(());
    }
    if let Some(why) = emu_avd::gpu::renderer_gap(renderer(avd).is_some(), no_gl_for(avd), avd.sdk_root.as_deref()) {
        bail!(why);
    }
    if let Some(why) = named_source_refusal(avd, opts) {
        bail!(why);
    }
    // A guest on the GLES pipe has no virtio-gpu to map the memory through.
    #[cfg(hv_hvf)]
    if let Some(lib64) = renderer(avd).filter(|_| !pipe_gles(avd)) {
        let backend = emu_avd::gpu::resolve(opts.gpu.as_deref(), avd.get("hw.gpu.mode")).backend;
        if let Some(why) = emu_avd::gpu::shared_memory_gap(backend, &lib64, || emu_gfxstream::makes_shared_memory(&lib64)) {
            bail!(why);
        }
    }
    Ok(())
}

/// Why a boot is refused when `SIMEE_RENDERER_SOURCE` names a renderer and another would load: a
/// source asked for by name runs or the boot fails (#2102). `-no-renderer` waives it.
pub fn named_source_refusal(avd: &Avd, opts: &Opts) -> Option<String> {
    if opts.no_renderer {
        return None;
    }
    let choice = avd.sdk_root.as_deref().and_then(emu_sdk::renderer::choose_lenient);
    emu_sdk::renderer::check_named_source(emu_sdk::fork::named(), choice.as_ref()).err()
}

/// Whether the renderer draws on the host's GPU in this boot (Apple silicon, unless `-gpu` or the
/// AVD asks for software).
#[cfg(boots)]
fn draws_on_host_gpu(avd: &Avd, opts: &Opts) -> bool {
    cfg!(hv_hvf) && emu_avd::gpu::resolve(opts.gpu.as_deref(), avd.get("hw.gpu.mode")).backend == emu_avd::gpu::Backend::Host
}

/// Whether the guest draws with the host's GL where the renderer runs without it ([`pick::lacks_host_gl`]).
pub fn host_gl_missing(avd: &Avd) -> bool {
    pick::lacks_host_gl(avd, &guest_egl(avd), HostClass::HOST)
}

/// The pages the guest maps the renderer's memory in: x86_64's 16 KiB images emulate theirs, which
/// the image's own kernel command line asks for (#4968). An arm64 kernel has the pages it says.
#[cfg(any(boots, test))]
fn guest_pages(avd: &Avd) -> emu_gfxstream::capset::GuestPages {
    if !avd.is_x86_64() {
        return Default::default();
    }
    emu_gfxstream::capset::GuestPages::of_x86_64(&avd.image_cmdline(), avd.api_level())
}

/// [`guest_pages`], in 2 MiB pages where that keeps a headset's SystemUI from crashing: it fills 500 MB of new buffers as its launcher
/// opens, and on some KVM hosts it stops at each 4 KiB of them (#5900). They cost memory and time to make, so nothing else gets them.
#[cfg(boots)]
fn blob_pages(avd: &Avd) -> emu_gfxstream::capset::GuestPages {
    let pages = guest_pages(avd);
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if is_xr(avd) && emu_kvm::large_pages_help() {
        return pages.in_large_pages();
    }
    pages
}

/// The gfxstream renderer's `lib64` the AVD's SDK offers. Every `-gpu` mode uses it: like stock,
/// `-gpu off` renders in software rather than not at all (`emu_avd::gpu`).
pub fn renderer(avd: &Avd) -> Option<PathBuf> {
    avd.sdk_root.as_deref().and_then(emu_sdk::renderer::find_lib64)
}

/// Why a renderer was chosen, with what was passed over (a preferred source not installed, one
/// built for another architecture): the boot's plan line and its stderr note.
fn renderer_why(c: &emu_sdk::renderer::Choice) -> String {
    if c.skipped.is_empty() { c.reason.clone() } else { format!("{}; passed over: {}", c.reason, c.skipped.join("; ")) }
}

fn is_xr(avd: &Avd) -> bool {
    avd.profile().kind.sub_platform == SubPlatform::Android(AndroidOs::Xr)
}

/// Everything a boot of one AVD involves, decided from its config and image with no side
/// effects: what the guest is told (kernel command line, bootconfig, boot properties) and what
/// the board gives it (disks, devices, sensors).
pub struct BootPlan {
    pub avd: String,
    /// `Android TV · TV`, ...
    pub kind: String,
    pub kernel: PathBuf,
    pub ramdisk: PathBuf,
    pub cmdline: String,
    pub bootconfig: BootConfig,
    pub boot_props: Vec<(String, String)>,
    pub disks: Vec<DiskSpec>,
    /// `<avd>/simee/`, where the AVD's own disks are, whatever files the flags name (#3592).
    pub state_dir: PathBuf,
    pub cpus: u32,
    pub ram_bytes: u64,
    /// Width, height, density.
    pub screen: (u32, u32, u32),
    /// The gfxstream renderer's `lib64`; None boots without graphics.
    pub renderer: Option<PathBuf>,
    /// Why that `lib64` was chosen (`emu_sdk::renderer::Choice::reason`), for the plan line.
    pub renderer_why: Option<String>,
    /// The Vulkan driver it draws on ([`vulkan_line`]). Only `-dry-run` fills it in: a boot says it as it starts the renderer.
    pub vulkan: Option<String>,
    /// Whether guest memory asks Linux for huge pages ([`pick::huge_pages`]).
    #[cfg_attr(not(boots), allow(dead_code))]
    pub huge_pages: bool,
    /// The virtio-snd card (ALSA card 0).
    pub sound: bool,
    /// Intel HDA as card 0 instead (API 29 to 31, #2269, #2094).
    pub hda: bool,
    /// `qemud:xr_service`.
    pub xr: bool,
    /// The vehicle HAL channel, `qemud:car`.
    pub car: bool,
    /// Sensor handles the guest's sensors HAL is offered.
    pub sensor_mask: u32,
    /// A multi-touch screen (not on `hw.screen=no-touch`, TV's).
    pub touch_screen: bool,
    /// A touchpad's size in units (`hw.touchpad0`, the display glasses').
    pub touchpad: Option<(u32, u32)>,
    /// A stylus device of its own (`hw.stylus`).
    pub stylus: bool,
    /// The dual-mode mouse: XR images that enable `VirtioDualModeMouse` (the headsets, not the
    /// display glasses), as stock adds it.
    pub dual_mode_mouse: bool,
    /// The GLES encoder goes over the goldfish `opengles` pipe and the board has no virtio-gpu
    /// (API 32 and older, see [`pipe_gles`]).
    pub pipe_gles: bool,
    /// An x86_64 image: the x86 board it gets. None for an arm64 image.
    pub x86_board: Option<X86Board>,
    /// `-net-segment`: the second NIC on a link subnet (#539).
    pub net_segment: Option<emu_proto::segment::SegmentSpec>,
    /// Wi-Fi (#836): the radio, its access point and the AP's NAT (see [`wifi`]).
    pub wifi: bool,
    /// What asks for the image as shipped (`emu_avd::unmodified`): the changes below that emu makes by itself are left out then.
    pub unmodified: Option<String>,
    /// Android may sleep ([`may_suspend`]): the image keeps a wake lock otherwise.
    pub may_suspend: bool,
    /// `-debug-boot` (#424): the userdebug image whose policy this boot's debug ramdisk carries,
    /// or why there is none (the boot refuses to start). None on a normal boot.
    pub debug_boot: Option<std::result::Result<emu_avd::debug_boot::Source, String>>,
    /// The CAs simee declared for the image (#713, [`system_ca`]): the patch laid over the system
    /// disk, or why this boot goes without it. None when nothing is declared.
    pub system_ca: Option<std::result::Result<emu_avd::system_ca::Patch, String>>,
    /// The fixes to the image's prebuilt vendor files (`sim_core::vendor_fix`, #1542), laid over
    /// the system disk with [`Self::system_ca`]'s writes, or why this boot goes without them. None
    /// when no fix is for the image's API level.
    pub vendor_fix: Option<std::result::Result<emu_avd::vendor_fix::Patch, String>>,
    /// `-balloon` (#2719): the balloon's driver from the image (`emu_avd::balloon_driver`), which
    /// first-stage init loads from an archive after the ramdisk, or why there is none (the boot
    /// goes on; only a root shell can load it then). None without `-balloon` or in software mode.
    pub balloon_driver: Option<std::result::Result<emu_avd::balloon_driver::Driver, String>>,
    /// The x86 GPU driver (#4983, #5423, `emu_avd::balloon_driver::gpu`), loaded by first-stage init
    /// with the balloon's, or why the image has none (the boot goes on as it was). None on arm64 and
    /// on a board without virtio-gpu ([`pipe_gles`]).
    pub gpu_driver: Option<std::result::Result<emu_avd::balloon_driver::Driver, String>>,
    /// The touchscreen's driver (#5643, `emu_avd::balloon_driver::input`), loaded the same way on the
    /// same boards as [`Self::gpu_driver`], or why the image has none.
    pub input_driver: Option<std::result::Result<emu_avd::balloon_driver::Driver, String>>,
    /// The first stage's `/init` (#4826, `emu_avd::init_wait`): the image's own without a 2 s wait, or as shipped, or a setting that
    /// can't be read (the boot refuses to start). None on arm64 and on API 30 and older, which boot as they are.
    pub init: Option<std::result::Result<emu_avd::init_wait::Init, String>>,
    /// What makes Android's timeouts longer for this boot ([`BootPlan::stretch_timeouts`]). None
    /// unless simee's own CPU runs the guest, or `EMU_TIMEOUT_MULTIPLIER` says otherwise.
    pub timeouts: Option<Timeouts>,
    /// The Java heap a guest on simee's own CPU starts with ([`BootPlan::larger_heap`]). None on every other CPU, which gets
    /// the image's.
    pub java_heap: Option<JavaHeap>,
    /// What a guest on simee's own arm64 CPU is told not to do ([`BootPlan::trim_boot`]). Empty on every other CPU.
    pub trims: Vec<emu_avd::soft_trim::Trim>,
    /// What keeps adb on in an API 36 Wear image (#5275, `emu_avd::watch_adb`): the archive that goes after the ramdisk, or why there is
    /// none (the boot goes on as the image has it). None on other images and for `-debug-boot`, which turns adb on in the framework.
    pub watch_adb: Option<std::result::Result<Vec<u8>, String>>,
    /// Whether the ramdisk's properties count (Android 12 and later, [`takes_bootconfig`]).
    ramdisk_props: bool,
    /// The system image that patches are computed from: the disk the boot reads, or what a writable boot's copy will be made of.
    patch_source: PathBuf,
}

/// How a boot stretches Android's timeouts (`emu_avd::slow_guest`).
#[derive(Clone, Debug)]
pub struct Timeouts {
    pub times: u32,
    /// Under which condition, for a plan that is made before it is known.
    when: &'static str,
    /// What goes after the ramdisk, or why nothing can: then the image's own timeouts stay.
    archive: std::result::Result<Vec<u8>, String>,
    /// The image's own lines that would win over it, or why they weren't looked for.
    own: std::result::Result<emu_avd::slow_guest::OwnLines, String>,
}

/// What a boot on simee's own CPU does about the Java heap (`emu_avd::java_heap`).
#[derive(Clone, Debug)]
pub enum JavaHeap {
    /// `EMU_GUEST_HEAP=stock`.
    Stock,
    /// The image's, as it can't be changed, and why.
    Kept(String),
    /// Ours: what the image's lines said, and what goes after the ramdisk when no archive of the timeouts' has the lines.
    Large { had: Vec<String>, archive: Option<Vec<u8>> },
}

impl std::fmt::Display for JavaHeap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env = emu_avd::java_heap::ENV;
        match self {
            JavaHeap::Stock => write!(f, "the image's own ({env}=stock)"),
            JavaHeap::Kept(why) => write!(f, "the image's own: {why}"),
            JavaHeap::Large { had, .. } => {
                let ours = emu_avd::java_heap::PROPERTIES.map(|(name, value)| format!("{name}={value}")).join(", ");
                let had = if had.is_empty() { "none".to_string() } else { had.join(", ") };
                write!(f, "{ours} for simee's own CPU, in memory; the image's were {had} ({env}=stock keeps those)")
            }
        }
    }
}

/// What runs an x86_64 image's guest. Finding out asks KVM, so only `-dry-run` does
/// (`crate::software::x86_board`); the plan of a boot leaves it unpicked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(soft), allow(dead_code))]
pub enum X86Board {
    /// Not asked, or not a host that boots x86_64 images.
    #[default]
    Unpicked,
    /// simee's own, on KVM (`emu_vmm::x86::android`).
    Native,
    /// simee's own, on simee's own x86-64 CPU.
    Soft,
}

impl X86Board {
    fn describe(self) -> &'static str {
        match self {
            X86Board::Unpicked => "x86 board (8250 UART, RTC): simee's own on x86_64 Linux, on KVM or without it on simee's own x86-64 CPU",
            X86Board::Native => "simee's own x86 board (8250 UART, RTC, goldfish battery), CPU on KVM",
            X86Board::Soft => "simee's own x86 board (8250 UART, RTC, goldfish battery), on simee's own x86-64 CPU",
        }
    }
}

impl BootPlan {
    pub fn new(avd: &Avd, opts: &Opts, renderer: Option<PathBuf>) -> BootPlan {
        BootPlan::with_debug_boot(avd, opts, renderer, opts.debug_boot)
    }

    /// [`BootPlan::new`], debug-booted when `debug_boot` (`-debug-boot`, or a first boot that
    /// authorizes the host's adb key, [`crate::authorize`]).
    pub fn with_debug_boot(avd: &Avd, opts: &Opts, renderer: Option<PathBuf>, debug_boot: bool) -> BootPlan {
        Self::with_overrides(avd, opts, renderer, debug_boot, std::env::var("EMU_INTEL_HDA").ok().as_deref())
    }

    /// [`BootPlan::with_debug_boot`] with the `EMU_INTEL_HDA` override passed in (tests inject it
    /// instead of reading the shell's).
    fn with_overrides(avd: &Avd, opts: &Opts, renderer: Option<PathBuf>, debug_boot: bool, hda_override: Option<&str>) -> BootPlan {
        let dir = emu_avd::state_dir(&avd.dir);
        let user_mode = if opts.read_only { DiskMode::Ephemeral } else { DiskMode::Persistent };
        let disk = |slot, path: PathBuf, mode, serial: &str| DiskSpec {
            slot,
            made_at: crate::first_boot::opened(&path),
            path,
            mode,
            serial: serial.to_string(),
            patch: None,
        };
        // `-writable-system` (#3593): the AVD's own copies, which keep the guest's writes as stock's
        // `system.img.qcow2` and `vendor.img.qcow2` do; without it the SDK's images, writes discarded.
        // `-system` and `-vendor` (#3592) name other images to read, or for a writable boot, the
        // images its copies start from. A `-read-only` writable boot whose copy came from another
        // image boots that image itself, its writes in memory ([`writable_copy`]).
        let [(system_src, system_own, system_copy), (vendor_src, vendor_own, vendor_copy)] = writable_images(avd, opts);
        let pick = |src: PathBuf, own: &Path, copy: PathBuf| {
            if !opts.writable_system || (opts.read_only && copy.exists() && !copied_from(&copy, &src, own)) { src } else { copy }
        };
        let image_mode = if opts.writable_system { user_mode } else { DiskMode::Ephemeral };
        let system = pick(system_src.clone(), &system_own, system_copy);
        let vendor = pick(vendor_src, &vendor_own, vendor_copy);
        // What the system patches are read from: the disk the boot reads, or, for a dry run before
        // the writable boot that (re)makes its copy, the image the copy will be cloned from.
        let current = system == system_src || copied_from(&system, &system_src, &system_own);
        let patch_source = if system.exists() && current { system.clone() } else { system_src };
        let mut cmdline = String::from(if avd.is_x86_64() { X86_CMDLINE } else { BASE_CMDLINE });
        if !full_console(opts) {
            cmdline.push(' ');
            cmdline.push_str(QUIET_CONSOLE);
        }
        let extra = avd.image_cmdline();
        if !extra.is_empty() {
            cmdline.push(' ');
            cmdline.push_str(&extra);
        }
        let (xr, car) = (is_xr(avd), avd.is_car());
        let ram_bytes = guest_ram_bytes(avd, opts);
        // What can't be read or contradicts it, `unmodified_image` has refused before a boot.
        let unmodified = emu_avd::unmodified::asked(opts.unmodified_image, avd.get(emu_avd::unmodified::CONFIG_KEY)).unwrap_or_default();
        let as_shipped = unmodified.is_some();
        let virtio_snd = sound(xr, car, avd.image_feature("VirtioSndCard").unwrap_or(false));
        let mut plan = BootPlan {
            avd: avd.name.clone(),
            kind: avd.profile().kind.label(),
            kernel: opts.images.kernel.clone().unwrap_or_else(|| avd.kernel()),
            ramdisk: opts.images.ramdisk.clone().unwrap_or_else(|| avd.ramdisk()),
            cmdline,
            bootconfig: BootConfig::new(),
            boot_props: boot_props(avd, opts, ram_bytes),
            disks: vec![
                disk(slots::SYSTEM, system, image_mode, "system"),
                disk(slots::CACHE, cache_image(avd, opts), user_mode, "cache"),
                disk(slots::USERDATA, userdata_image(avd, opts), user_mode, "userdata"),
                disk(slots::METADATA, key_image(avd, opts), user_mode, "metadata"),
                disk(slots::VENDOR, vendor, image_mode, "vendor"),
            ]
            .into_iter()
            .chain(sdcard_image(avd, opts).map(|card| disk(slots::SDCARD, card, user_mode, "sdcard")))
            .collect(),
            state_dir: dir,
            cpus: opts.cores.unwrap_or_else(|| avd.cpus()),
            ram_bytes,
            screen: avd.lcd(),
            renderer_why: renderer.as_ref().and_then(|r| {
                let c = avd.sdk_root.as_deref().and_then(emu_sdk::renderer::choose_lenient)?;
                (&c.lib64 == r).then(|| renderer_why(&c))
            }),
            renderer,
            vulkan: None,
            huge_pages: pick::huge_pages(opts.thp, opts.balloon),
            sound: virtio_snd,
            hda: intel_hda(avd, virtio_snd, hda_override),
            xr,
            car,
            sensor_mask: avd.sensor_mask(),
            touch_screen: avd.touch_screen(),
            touchpad: avd.touchpad(),
            stylus: avd.stylus(),
            dual_mode_mouse: xr && avd.image_feature("VirtioDualModeMouse").unwrap_or(true),
            pipe_gles: pipe_gles(avd),
            x86_board: avd.is_x86_64().then(X86Board::default),
            net_segment: opts.net_segment.clone(),
            wifi: wifi(avd),
            unmodified,
            // What can't be read, `Instance::prepare` has refused before a boot. The image as shipped has no driver for it.
            may_suspend: !as_shipped && may_suspend(avd, opts).unwrap_or(false),
            debug_boot: debug_boot.then(|| emu_avd::debug_boot::userdebug_image(&avd.sysdir).map_err(|e| e.to_string())),
            // Patches are computed from the image this boot reads (#3593): a writable boot's copy
            // may differ from the SDK's image (the guest's writes, or an image updated since).
            system_ca: if as_shipped { None } else { system_ca(avd, &patch_source) },
            vendor_fix: if as_shipped { None } else { emu_avd::vendor_fix::for_image(avd, &patch_source) },
            // Neither x86 board has a balloon device to drive.
            balloon_driver: (opts.balloon && !avd.is_x86_64() && !as_shipped)
                .then(|| emu_avd::balloon_driver::find(&avd.sysdir).map_err(|e| e.to_string())),
            gpu_driver: (avd.is_x86_64() && !pipe_gles(avd) && !as_shipped)
                .then(|| emu_avd::balloon_driver::gpu(&avd.sysdir).map_err(|e| e.to_string())),
            input_driver: (avd.is_x86_64() && !pipe_gles(avd) && !as_shipped)
                .then(|| emu_avd::balloon_driver::input(&avd.sysdir).map_err(|e| e.to_string())),
            init: None,
            timeouts: None,
            java_heap: None,
            trims: Vec::new(),
            watch_adb: None,
            ramdisk_props: takes_bootconfig(avd),
            patch_source,
        };
        if !as_shipped {
            plan.init = first_stage_init(avd, &plan.ramdisk, std::env::var(emu_avd::init_wait::ENV).ok().as_deref());
            if plan.debug_boot.is_none() {
                plan.watch_adb = emu_avd::watch_adb::for_boot(avd, &plan.ramdisk);
            }
        }
        if let Some(order) = plan.balloon_driver.as_ref().and_then(|d| d.as_ref().ok()).and_then(|d| d.reporting_order()) {
            // Free page reporting in blocks of the host's 16 KiB page from the start (#997): the
            // kernel's default (4 MiB blocks) reports nothing on a settled guest. Kernels from 6.0
            // keep a value set here when the driver registers; 5.15 (API 33) overwrites it.
            plan.cmdline.push_str(&format!(" page_reporting.page_reporting_order={order}"));
        }
        let mut bc = bootconfig(avd, opts, plan.renderer.is_some());
        if simulated_mic(avd.api_level(), plan.hda) {
            bc.set(SIMULATE_INPUT, "1");
        }
        if plan.wifi {
            // The guest's init.ranchu-net.sh creates its radio when both are set: the radio is
            // 02:<prefix>:00:00:00, and stock's prefix is the console port (the instance sets it).
            bc.set("androidboot.qemu.virtiowifi", "1");
            plan.boot_props.push((WIFI_MAC_PREFIX.to_string(), opts.port.unwrap_or(5554).to_string()));
        }
        if plan.dual_mode_mouse {
            // Stock 37.2.13 gives an XR headset both (`getprop` on a stock-booted google-xr
            // API 34 AVD). Without the driver flag the guest's compositor takes the mouse's
            // absolute moves as relative motion: the cursor travels about a quarter of the way to
            // each `xr pointer` target, and clicks land near the middle of the view (#1137).
            bc.set("androidboot.qemu.dual_mode_mouse_driver", "1");
            bc.set("androidboot.qemu.dual_mode_mouse_hide_guest_cursor", "1");
        }
        if let Some(system) = plan.disks.iter_mut().find(|d| d.serial == "system") {
            system.patch = system_patch(plan.system_ca.as_ref(), plan.vendor_fix.as_ref());
        }
        if let Some(Ok(patch)) = &plan.system_ca
            && !patch.is_empty()
        {
            // The patched partition's vbmeta asks for no dm-verity, which init honors (and its
            // changed signature accepts) only on an unlocked device.
            for (k, v) in emu_avd::system_ca::BOOTCONFIG {
                bc.set(k, v);
            }
        }
        if opts.writable_system {
            // Stock 37.2.13 adds it with -writable-system (its log's bootconfig, API 34 and 36):
            // `adb remount` then turns verity off in vbmeta, which init accepts only unlocked.
            for (k, v) in emu_avd::debug_boot::BOOTCONFIG {
                bc.set(k, v);
            }
        }
        if plan.debug_boot.is_some() {
            // init honors the debug ramdisk only on an unlocked device; normal boots set no
            // verified-boot state, as stock's don't.
            for (k, v) in emu_avd::debug_boot::BOOTCONFIG {
                bc.set(k, v);
            }
        }
        for (k, v) in opts.guest.bootconfig() {
            bc.set(k, v);
        }
        if plan.may_suspend {
            if avd.is_x86_64() {
                plan.cmdline.push(' ');
                plan.cmdline.push_str(emu_avd::suspend::X86_CMDLINE);
            }
            bc.set(emu_avd::suspend::BOOT_PROPERTY, "1");
        }
        if takes_bootconfig(avd) {
            for (k, v) in &opts.guest.userspace_opts {
                bc.set(k, v);
            }
            plan.bootconfig = bc;
        } else {
            // API 30 and older: kernels without bootconfig (4.14, android11-5.4) take a bootconfig
            // block after the ramdisk as junk, fall back to an initrd and panic ("Unable to mount
            // root fs on unknown-block(0,0)"). Stock passes these images everything on the
            // command line instead, under the older names.
            plan.cmdline = plan.cmdline.replace(" bootconfig", "");
            plan.cmdline.push(' ');
            plan.cmdline.push_str(&with_userspace_opts(&legacy_cmdline(&bc, plan.renderer.is_some()), &opts.guest.userspace_opts));
            let filter = logcat_filter(avd, opts);
            let line = logcat_pipe_cmdline(&filter);
            if !line.contains(&filter.split_whitespace().collect::<Vec<_>>().join(",")) {
                eprintln!("emu: -logcat '{filter}' is too long for these images' qemu.cmdline property; logcat shows every tag (*:V)");
            }
            // First, then `qemu.logcat=start`, as stock sends them: qemu-props sets the second
            // as `vendor.qemu.logcat`, which starts `goldfish-logcat`, and `logcat -Q` reads
            // the first once and exits quietly if it isn't set yet.
            plan.boot_props.insert(0, ("qemu.cmdline".to_string(), line));
            plan.boot_props.insert(1, ("qemu.logcat".to_string(), "start".to_string()));
        }
        plan
    }

    /// Image files the boot reads that aren't there. The AVD's own disks under `simee/` are
    /// created at boot, so only the image's are checked.
    pub fn missing(&self) -> Vec<&Path> {
        let image = self.disks.iter().filter(|d| d.mode == DiskMode::Ephemeral && !d.path.starts_with(&self.state_dir));
        [self.kernel.as_path(), self.ramdisk.as_path()]
            .into_iter()
            .chain(image.map(|d| d.path.as_path()))
            .filter(|p| !p.is_file())
            .collect()
    }

    /// What the kernel is given as its initrd: the image's ramdisk, then `-debug-boot`'s archive,
    /// then `-balloon`'s driver archive, then a slow guest's timeouts and a watch's USB properties, then the `/init` without its wait, then the bootconfig
    /// block (which must come last). A driver
    /// that can't go in is said on stderr and the boot goes on without it.
    #[cfg_attr(not(boots), allow(dead_code))] // only the boots run it; its tests run everywhere
    pub fn initrd(&self) -> anyhow::Result<Vec<u8>> {
        use anyhow::Context as _;
        let mut initrd = std::fs::read(&self.ramdisk).with_context(|| format!("reading {}", self.ramdisk.display()))?;
        if let Some(by) = &self.unmodified {
            eprintln!("emu: the Android image boots as shipped, nothing of it changed in memory ({by})");
        }
        // One archive for every driver: a second one's module lists would replace the first's.
        let mut drivers = None::<emu_avd::balloon_driver::Driver>;
        for (what, driver) in
            [("-balloon", &self.balloon_driver), ("the GPU driver", &self.gpu_driver), ("the touchscreen driver", &self.input_driver)]
        {
            match driver {
                Some(Ok(d)) => {
                    drivers = Some(match drivers.take() {
                        Some(first) => first.merge(d.clone()),
                        None => d.clone(),
                    })
                }
                Some(Err(why)) => eprintln!("emu: {what}: the driver isn't loaded at boot: {why}"),
                None => {}
            }
        }
        let balloon = match drivers.map(|d| d.archive(&initrd)) {
            Some(Ok(archive)) => archive,
            Some(Err(why)) => {
                eprintln!("emu: the drivers aren't loaded at boot: {why}");
                None
            }
            None => None,
        };
        match &self.debug_boot {
            None => {}
            Some(Err(why)) => anyhow::bail!("{why}"),
            Some(Ok(source)) => {
                initrd.extend(emu_avd::debug_boot::archive(source)?);
                eprintln!(
                    "emu: -debug-boot: this boot is debuggable (adb root), with the userdebug SELinux policy of {}",
                    source.sysdir.display()
                );
            }
        }
        initrd.extend(balloon.unwrap_or_default());
        // Each has the later ones' lines too: of two such archives the kernel would keep only the last one's file.
        let heap = match &self.java_heap {
            Some(JavaHeap::Large { archive, .. }) => archive.as_ref(),
            _ => None,
        };
        if let Some(archive) = match (&self.timeouts, heap, &self.watch_adb) {
            (Some(Timeouts { archive: Ok(archive), .. }), ..) | (_, Some(archive), _) | (.., Some(Ok(archive))) => Some(archive),
            _ => None,
        } {
            initrd.extend_from_slice(archive);
        }
        match &self.init {
            None => {}
            Some(Err(why)) => anyhow::bail!("{why}"),
            Some(Ok(init)) => {
                eprintln!("emu: Android's /init is {init}");
                if let emu_avd::init_wait::Init::Short(archive) = init {
                    initrd.extend_from_slice(archive);
                }
            }
        }
        if self.may_suspend {
            // After the balloon's archive: the kernel keeps the last file of a name.
            match std::fs::read(&self.ramdisk).map_err(|e| e.to_string()).and_then(|r| emu_avd::suspend::archive(&r)) {
                Ok(archive) => initrd.extend(archive),
                Err(why) => eprintln!("emu: the guest's vsock driver is as shipped, so adb may hang after the guest slept: {why}"),
            }
        }
        if !self.bootconfig.entries().is_empty() {
            initrd.extend_from_slice(&self.bootconfig.encode());
        }
        Ok(initrd)
    }

    /// The virtio devices and host services the board gives the guest.
    pub fn devices(&self) -> Vec<&'static str> {
        let mut out = vec![
            "virtio-blk x5",
            "virtio-console (logcat, modem)",
            "virtio-net (link only)",
            "virtio-rng",
            "virtio-vsock (adb, qemud pipes)",
        ];
        out.push(if self.touch_screen {
            "virtio-input: multi-touch, keyboard (qwerty2), rotary"
        } else {
            "virtio-input: keyboard (qwerty2), rotary"
        });
        if self.dual_mode_mouse {
            out.push("virtio-input: dual-mode mouse");
        }
        if self.touchpad.is_some() {
            out.push("virtio-input: touchpad");
        }
        if self.stylus {
            out.push("virtio-input: stylus");
        }
        match (self.renderer.is_some(), self.pipe_gles) {
            (true, false) => out.push("virtio-gpu (gfxstream), goldfish address space"),
            (true, true) => out.push("goldfish pipe (opengles, GLProcessPipe; gfxstream), goldfish address space"),
            (false, _) => {}
        }
        if self.sound {
            out.push("virtio-snd");
        }
        if self.hda {
            out.push(if self.x86_board.is_some() {
                "Intel HDA (ICH6, QEMU's duplex codec) at 00:18.0"
            } else {
                "Intel HDA (ICH6, QEMU's duplex codec) at 00:01.0"
            });
        }
        if self.wifi {
            out.push("virtio-wifi (mac80211_hwsim; open AP \"AndroidWifi\", DHCP 10.0.2.16)");
        }
        out.push(self.x86_board.map_or("goldfish battery, PL011, PL031", X86Board::describe));
        out.extend(["qemud:sensors", "qemud:gps", "qemud:fingerprintlisten", "qemud:camera", "qemud:boot-properties", "clipboard"]);
        if self.xr {
            out.push("qemud:xr_service");
        }
        if self.car {
            out.push("qemud:car (vehicle HAL)");
        }
        out
    }
}

impl BootPlan {
    /// For a guest on KVM, when asked for: has the guest's graphics driver sleep while it waits for the host, in memory (#5470,
    /// `emu_avd::vendor_fix::sleeping_waits`), `var` being `EMU_GUEST_WAITS`'s value. Whether this boot has it: not one as
    /// shipped, nor an image with another driver.
    #[cfg_attr(not(soft), allow(dead_code))]
    fn sleep_in_waits(&mut self, avd: &Avd, var: Option<&str>) -> std::result::Result<bool, String> {
        if !emu_avd::vendor_fix::waits_wanted(var)? || self.unmodified.is_some() {
            return Ok(false);
        }
        let patch = emu_avd::vendor_fix::sleeping_waits(avd, &self.patch_source, &self.over_system()).unwrap_or_else(|why| {
            eprintln!("emu: Android spins while it waits for the renderer on this boot: {why}");
            Default::default()
        });
        let changed = self.lay_over_system(patch);
        if changed {
            eprintln!(
                "emu: Android's graphics driver is changed in memory: it sleeps while it waits for the renderer, as {}=sleep asks (apps crash more with it, #6310)",
                emu_avd::vendor_fix::WAITS_ENV
            );
        }
        Ok(changed)
    }

    /// Has the guest's Vulkan driver fill its lists of extensions on every call, in memory (#6310, `emu_avd::vendor_fix::extension_lists`). Whether
    /// this boot has it: not one as shipped, nor an image with another driver.
    #[cfg_attr(not(boots), allow(dead_code))]
    fn fill_extension_lists(&mut self, avd: &Avd) -> bool {
        if self.unmodified.is_some() {
            return false;
        }
        let patch = emu_avd::vendor_fix::extension_lists(avd, &self.patch_source, &self.over_system()).unwrap_or_else(|why| {
            eprintln!("emu: apps that start graphics on two threads at once can crash on this boot (#6310): {why}");
            Default::default()
        });
        let changed = self.lay_over_system(patch);
        if changed {
            eprintln!(
                "emu: Android's graphics driver is changed in memory: it no longer tells a thread of a half-filled list of extensions"
            );
        }
        changed
    }

    /// Has the guest's log service write to a port of its own instead of a terminal, in memory (#2720, `emu_avd::log_port`),
    /// `var` being `EMU_GUEST_LOG`'s value. Whether this boot has it: not one as shipped, nor an image with another service.
    #[cfg_attr(not(boots), allow(dead_code))]
    fn log_through_a_port(&mut self, avd: &Avd, var: Option<&str>) -> std::result::Result<bool, String> {
        if !emu_avd::log_port::wanted(var)? || self.unmodified.is_some() || !takes_bootconfig(avd) {
            return Ok(false);
        }
        let production = avd.build_props().get("ro.build.type").is_some_and(|t| t == "user");
        let patch = emu_avd::log_port::patch(&self.patch_source, &self.over_system(), production).unwrap_or_else(|why| {
            eprintln!("emu: Android's log goes through its terminal on this boot: {why}");
            Default::default()
        });
        Ok(self.lay_over_system(patch))
    }

    /// What the system disk's in-memory copy gets so far.
    #[cfg_attr(not(boots), allow(dead_code))]
    fn over_system(&self) -> std::sync::Arc<DiskPatch> {
        self.disks.iter().find(|d| d.serial == "system").and_then(|d| d.patch.clone()).unwrap_or_default()
    }

    /// Adds `patch` to what the system disk's in-memory copy gets. Whether there was anything to add.
    #[cfg_attr(not(boots), allow(dead_code))]
    fn lay_over_system(&mut self, patch: emu_avd::vendor_fix::Patch) -> bool {
        let Some(system) = self.disks.iter_mut().find(|d| d.serial == "system").filter(|_| !patch.is_empty()) else { return false };
        let mut writes = system.patch.take().map(|p| p.to_vec()).unwrap_or_default();
        writes.extend(patch.writes);
        system.patch = Some(std::sync::Arc::new(writes));
        true
    }

    /// Says on stderr which of the system disk's patches this boot goes without, and why.
    #[cfg_attr(not(boots), allow(dead_code))]
    fn warn_unpatched(&self) {
        if let Some(Err(why)) = &self.system_ca {
            eprintln!("emu: the system CA simee declared isn't added on this boot: {why}");
        }
        if let Some(Err(why)) = &self.vendor_fix {
            eprintln!("emu: the image's vendor fixes aren't applied on this boot: {why}");
        }
        if let Some(Err(why)) = &self.watch_adb {
            eprintln!("emu: adb may stay offline on this boot (#5275): the watch's USB properties aren't set: {why}");
        }
        if let Some(heap) = &self.java_heap {
            eprintln!("emu: Java heap: {heap}");
        }
        if !self.trims.is_empty() {
            let each: Vec<String> = self.trims.iter().map(|t| format!("{t} (loses {})", t.loses())).collect();
            eprintln!("emu: simee's own CPU boots without: {}; {}=none keeps the image's", each.join(", "), emu_avd::soft_trim::ENV);
        }
        match &self.timeouts {
            None => {}
            Some(Timeouts { archive: Err(why), .. }) => eprintln!("emu: Android's timeouts stay as the image has them: {why}"),
            Some(Timeouts { times, own, .. }) => {
                if let Ok(own) = own
                    && !own.off.is_empty()
                {
                    eprintln!("emu: Android's timeouts are stretched {times} times: turned off in memory: {}", own.off.join(", "));
                }
                let kept = own.as_ref().map_or_else(std::slice::from_ref, |own| &own.kept);
                for why in kept {
                    eprintln!("emu: Android's timeouts may not be stretched {times} times: left as it is: {why}");
                }
            }
        }
    }

    /// Makes Android's timeouts `times` as long, `when` being the condition that the plan names. Not on an image that boots as shipped.
    ///
    /// The ramdisk's properties get the number, and the image's own lines for it, which init would read later, are turned off in the
    /// system disk's copy in memory. Not if the ramdisk can't get it, or init doesn't read it there: then the image's own number is better
    /// than none.
    pub fn stretch_timeouts(&mut self, times: u32, when: &'static str) {
        if times <= 1 || self.unmodified.is_some() {
            return;
        }
        let others = if self.watch_adb.is_some() { emu_avd::watch_adb::LINES } else { "" };
        let archive = std::fs::read(&self.ramdisk)
            .map_err(|e| format!("{}: {e}", self.ramdisk.display()))
            .and_then(|ramdisk| emu_avd::slow_guest::archive(&ramdisk, times, others))
            .map(Option::unwrap_or_default);
        let mut own = Ok(emu_avd::slow_guest::OwnLines::default());
        if archive.is_ok()
            && self.ramdisk_props
            && let Some(system) = self.disks.iter_mut().find(|d| d.serial == "system")
        {
            own = emu_avd::slow_guest::own_lines(&self.patch_source);
            if let Ok(own) = &own
                && !own.writes.is_empty()
            {
                std::sync::Arc::make_mut(system.patch.get_or_insert_default()).extend(own.writes.iter().cloned());
            }
        }
        self.timeouts = Some(Timeouts { times, when, archive, own });
    }

    /// For a guest on simee's own arm64 CPU (#6233): tells it not to do what `emu_avd::soft_trim` lists, `var` being `EMU_ARM_TRIMS`'s
    /// value. Not on an image that boots as shipped, and not on API 30 and older, which take no bootconfig.
    pub fn trim_boot(&mut self, var: Option<&str>) -> std::result::Result<(), String> {
        let trims = emu_avd::soft_trim::parse(var)?;
        if self.unmodified.is_some() || !self.ramdisk_props {
            return Ok(());
        }
        for trim in &trims {
            for &(k, v) in trim.bootconfig() {
                self.bootconfig.set(k, v);
            }
        }
        self.trims = trims;
        Ok(())
    }

    /// For a guest on simee's own x86-64 CPU: starts Android's Java heap larger (#4837, `emu_avd::java_heap`), `var` being
    /// `EMU_GUEST_HEAP`'s value. Not on an image that boots as shipped. Comes after [`BootPlan::stretch_timeouts`], whose archive
    /// gets the lines and whose change of a `vendor` file this one starts from.
    pub fn larger_heap(&mut self, var: Option<&str>) -> std::result::Result<(), String> {
        if !emu_avd::java_heap::wanted(var)? {
            self.java_heap = self.unmodified.is_none().then_some(JavaHeap::Stock);
        } else if self.unmodified.is_none() {
            self.java_heap = Some(match self.lay_larger_heap() {
                Ok(heap) => heap,
                Err(why) => JavaHeap::Kept(why),
            });
        }
        Ok(())
    }

    /// The lines in the ramdisk's properties and the image's own turned off: both, or an error and neither.
    fn lay_larger_heap(&mut self) -> std::result::Result<JavaHeap, String> {
        if !self.ramdisk_props {
            return Err("init of API 30 and older doesn't read the ramdisk's properties".into());
        }
        let ramdisk = std::fs::read(&self.ramdisk).map_err(|e| format!("{}: {e}", self.ramdisk.display()))?;
        let mut lines = if self.watch_adb.is_some() { emu_avd::watch_adb::LINES.to_string() } else { String::new() };
        lines.push_str(&emu_avd::java_heap::lines());
        let stretched = match &self.timeouts {
            Some(Timeouts { times, archive: Ok(_), .. }) => emu_avd::slow_guest::archive(&ramdisk, *times, &lines)?,
            _ => None,
        };
        let alone = match stretched {
            Some(_) => None,
            None => Some(emu_avd::ramdisk_props::archive(&ramdisk, &lines)?),
        };
        let own = emu_avd::java_heap::own_lines(&self.patch_source, &self.over_system())?;
        self.lay_over_system(emu_avd::vendor_fix::Patch { writes: own.writes, fixed: Vec::new() });
        if let (Some(archive), Some(timeouts)) = (stretched, &mut self.timeouts) {
            timeouts.archive = Ok(archive);
        }
        Ok(JavaHeap::Large { had: own.had, archive: alone })
    }
}

impl std::fmt::Display for BootPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (w, h, dpi) = self.screen;
        writeln!(f, "avd       {} ({})", self.avd, self.kind)?;
        writeln!(f, "machine   {} vCPUs, {} MB RAM, {w}x{h} @ {dpi} dpi", self.cpus, self.ram_bytes >> 20)?;
        writeln!(f, "kernel    {}", self.kernel.display())?;
        writeln!(f, "ramdisk   {} + bootconfig ({} entries)", self.ramdisk.display(), self.bootconfig.entries().len())?;
        if let Some(by) = &self.unmodified {
            writeln!(f, "image     as shipped, nothing of it changed in memory ({by})")?;
        }
        match &self.debug_boot {
            None => {}
            Some(Ok(s)) => writeln!(
                f,
                "debug     -debug-boot: + debug ramdisk, userdebug SELinux policy from {} (build {}; this image is {})",
                s.sysdir.display(),
                s.build_id,
                s.target_build_id
            )?,
            Some(Err(why)) => writeln!(f, "debug     -debug-boot refused: {why}")?,
        }
        match &self.system_ca {
            None => {}
            Some(Ok(p)) if p.is_empty() => writeln!(f, "system CA the image has every declared CA already")?,
            Some(Ok(p)) => writeln!(f, "system CA + {} (in memory; dm-verity off, verifiedbootstate orange)", p.added.join(", "))?,
            Some(Err(why)) => writeln!(f, "system CA not added: {why}")?,
        }
        match &self.vendor_fix {
            Some(Ok(p)) if !p.is_empty() => writeln!(f, "vendor    fixed in memory: {}", p.fixed.join("; "))?,
            Some(Err(why)) => writeln!(f, "vendor    fix not applied: {why}")?,
            _ => {}
        }
        match &self.balloon_driver {
            None => {}
            Some(Ok(d)) => {
                let names: Vec<&str> = d.modules.iter().map(|(n, ..)| n.as_str()).collect();
                let release = d.release.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
                writeln!(f, "balloon   {} from {}{release}, loaded at first stage (+ ramdisk archive)", names.join(", "), d.partition)?
            }
            Some(Err(why)) => writeln!(f, "balloon   no driver at boot: {why}")?,
        }
        match &self.gpu_driver {
            None => {}
            Some(Ok(d)) => {
                let names: Vec<&str> = d.modules.iter().map(|(n, ..)| n.as_str()).collect();
                writeln!(f, "gpu       {} from {}, loaded at first stage (+ ramdisk archive)", names.join(", "), d.partition)?
            }
            Some(Err(why)) => writeln!(f, "gpu       no driver at boot: {why}")?,
        }
        match &self.input_driver {
            None => {}
            Some(Ok(d)) => {
                let names: Vec<&str> = d.modules.iter().map(|(n, ..)| n.as_str()).collect();
                writeln!(f, "input     {} from {}, loaded at first stage (+ ramdisk archive)", names.join(", "), d.partition)?
            }
            Some(Err(why)) => writeln!(f, "input     no driver at boot: {why}")?,
        }
        match &self.init {
            None => {}
            Some(Ok(init)) => writeln!(f, "init      {init}")?,
            Some(Err(why)) => writeln!(f, "init      refused: {why}")?,
        }
        match &self.watch_adb {
            None => {}
            Some(Ok(_)) => writeln!(f, "adb       USB properties set so that Android doesn't stop adbd as it boots (+ ramdisk archive)")?,
            Some(Err(why)) => writeln!(f, "adb       may stay offline, USB properties not set: {why}")?,
        }
        if let Some(heap) = &self.java_heap {
            writeln!(f, "java heap {heap}")?;
        }
        match &self.timeouts {
            None => {}
            Some(Timeouts { archive: Err(why), .. }) => writeln!(f, "timeouts  Android's stay as the image has them: {why}")?,
            Some(Timeouts { times, when, own, .. }) => {
                write!(f, "timeouts  Android's stretched {times} times{when} (+ ramdisk archive")?;
                match own {
                    Ok(own) => {
                        for line in &own.off {
                            write!(f, "; turned off in memory: {line}")?;
                        }
                        for why in &own.kept {
                            write!(f, "; left as it is: {why}")?;
                        }
                    }
                    Err(why) => write!(f, "; left as it is: {why}")?,
                }
                writeln!(f, ")")?;
            }
        }
        writeln!(f, "cmdline   {}", self.cmdline)?;
        match &self.renderer {
            Some(lib64) => match &self.renderer_why {
                Some(why) => writeln!(f, "graphics  gfxstream from {} ({why})", lib64.display())?,
                None => writeln!(f, "graphics  gfxstream from {}", lib64.display())?,
            },
            None => writeln!(f, "graphics  none: no renderer installed (emu -provision-renderer); Android stops short of boot_completed")?,
        }
        if let Some(vulkan) = &self.vulkan {
            writeln!(f, "vulkan    {vulkan}")?;
        }
        writeln!(f, "devices   {}", self.devices().join(", "))?;
        if let Some(seg) = &self.net_segment {
            writeln!(f, "segment   eth1 at {} on the link in {}, member {}", seg.ip(), seg.dir.display(), seg.member)?;
        }
        let sensors: Vec<&str> =
            emu_vmm::pipe::sensors::NAMES.iter().enumerate().filter(|(h, _)| self.sensor_mask & (1 << h) != 0).map(|(_, n)| *n).collect();
        writeln!(f, "sensors   {}", sensors.join(", "))?;
        writeln!(f, "disks")?;
        for d in &self.disks {
            let mode = match d.mode {
                DiskMode::Persistent => "",
                DiskMode::Ephemeral => " (writes discarded)",
            };
            match emu_vmm::layout::x86::disk_slot(&d.serial).filter(|_| self.x86_board.is_some()) {
                Some(pci) => writeln!(f, "  {:<9} pci 00:{pci:02x}.0 {}{mode}", d.serial, d.path.display())?,
                None => writeln!(f, "  {:<9} slot {:<2} {}{mode}", d.serial, d.slot, d.path.display())?,
            }
        }
        writeln!(f, "bootconfig")?;
        for (k, v) in self.bootconfig.entries() {
            writeln!(f, "  {k}={v}")?;
        }
        writeln!(f, "boot props")?;
        for (k, v) in &self.boot_props {
            writeln!(f, "  {k}={v}")?;
        }
        Ok(())
    }
}

/// What the guest's NATs start with (#3596): `-dns-server`'s servers, the HTTP proxy, and
/// `-tcpdump`'s capture, running from the first packet.
#[cfg_attr(not(boots), allow(dead_code))]
pub(crate) fn nat_flows(opts: &Opts) -> anyhow::Result<sim_core::network::NatFlows> {
    let mut flows = sim_core::network::NatFlows::default();
    flows.dns_servers = dns_servers(&opts.dns_servers, |m| eprintln!("emu: {m}"));
    flows.proxy = http_proxy(opts.http_proxy.as_deref(), std::env::var("http_proxy").ok().as_deref());
    if let Some(path) = &opts.tcpdump {
        sim_core::pcap::create(path)
            .and_then(|f| flows.capture.start(Box::new(f)))
            .map_err(|e| anyhow::anyhow!("-tcpdump {}: {e}", path.display()))?;
    }
    Ok(flows)
}

/// The address the host finds for `host`, an IPv4 one if it has any.
pub(crate) fn resolve(host: &str, port: u16) -> Option<std::net::SocketAddr> {
    use std::net::ToSocketAddrs as _;
    let found: Vec<_> = (host, port).to_socket_addrs().ok().into_iter().flatten().collect();
    found.iter().find(|a| a.is_ipv4()).or(found.first()).copied()
}

/// The proxy of `-http-proxy`, else of the `http_proxy` variable. As stock, one it can't use is said
/// and the guest connects directly.
fn http_proxy(flag: Option<&str>, var: Option<&str>) -> Option<sim_core::http_proxy::Proxy> {
    let (text, from) = flag.map(|v| (v, "-http-proxy")).or(var.map(|v| (v, "http_proxy")))?;
    if text.is_empty() {
        return None;
    }
    match sim_core::http_proxy::Proxy::parse(text, resolve) {
        Ok(p) => {
            eprintln!("emu: the guest's TCP connections go through the HTTP proxy at {} ({from})", p.addr);
            Some(p)
        }
        Err(e) => {
            eprintln!("emu: ignoring {from}: {e}");
            None
        }
    }
}

/// `-dns-server`'s servers as addresses: each an address (with a port, which stock doesn't take, for
/// a resolver that isn't on 53) or a name the host resolves, IPv4 first. One that doesn't resolve is
/// said and left out; with none left the host's own resolver serves.
fn dns_servers(servers: &[String], say: impl Fn(String)) -> Vec<std::net::SocketAddr> {
    let address = |s: &String| -> Option<std::net::SocketAddr> {
        if let Ok(ip) = s.parse::<std::net::IpAddr>() {
            return Some((ip, 53).into());
        }
        if let Ok(at) = s.parse() {
            return Some(at);
        }
        resolve(s, 53)
    };
    let found: Vec<_> = servers
        .iter()
        .filter_map(|s| {
            let at = address(s);
            if at.is_none() {
                say(format!("-dns-server: {s} doesn't resolve; left out"));
            }
            at
        })
        .collect();
    if found.is_empty() && !servers.is_empty() {
        say("-dns-server: no server left; the guest uses the host's".into());
    }
    found
}

/// Whether the guest gets Wi-Fi (#836): a virtio mac80211_hwsim radio, an open access point
/// ("AndroidWifi") and its own NAT, as stock gives images that enable `VirtioWifi` (API 31 and
/// later; older images' Wi-Fi is `virt_wifi` over the NIC, which simee doesn't offer). Off by
/// default for now; `-feature VirtioWifi` or `EMU_VIRTIO_WIFI=1` turns it on for such images, `0`
/// keeps it off. Not on the x86 board.
fn wifi(avd: &Avd) -> bool {
    let wanted = match std::env::var("EMU_VIRTIO_WIFI").as_deref() {
        Ok("1" | "on" | "yes") => true,
        Ok("0" | "off" | "no") => false,
        _ => WIFI_BY_DEFAULT || avd.feature_override("VirtioWifi") == Some(true),
    };
    wanted && !avd.is_x86_64() && takes_bootconfig(avd) && avd.image_feature("VirtioWifi").unwrap_or(false)
}

/// Wi-Fi without `EMU_VIRTIO_WIFI`.
const WIFI_BY_DEFAULT: bool = false;

/// The boot property `qemu-props` sets as `vendor.net.wifi_mac_prefix`.
const WIFI_MAC_PREFIX: &str = "net.wifi_mac_prefix";

/// The virtio-snd card, as stock adds it: for images that enable `VirtioSndCard` (phone, Wear,
/// TV, XR from API 34; their ranchu audio HAL plays through ALSA card 0), and always for
/// Automotive (`audio.primary.caremu` crashes without card 0) and XR. `EMU_VIRTIO_SND=1` or `0`
/// forces it on or off for any image. `-no-audio` keeps the card (as stock does) but silent.
fn sound(xr: bool, car: bool, feature: bool) -> bool {
    match std::env::var("EMU_VIRTIO_SND").as_deref() {
        Ok("1" | "on" | "yes") => true,
        Ok("0" | "off" | "no") => false,
        _ => car || xr || feature,
    }
}

/// The ranchu audio HAL's switch (`ro.boot.audio.tinyalsa.simulate_input`) that makes the
/// built-in mic a generated tone instead of ALSA card 0's capture PCM.
const SIMULATE_INPUT: &str = "androidboot.audio.tinyalsa.simulate_input";

/// Whether the guest's mic is the HAL's generated tone ([`SIMULATE_INPUT`]): API 30 without Intel
/// HDA (`EMU_INTEL_HDA=0`), its only sound driver, so it has no card 0. Without it the HAL asserts
/// (`!mSource`) and restarts each time something opens the mic, about every 5 s, leaving a
/// tombstone each time (#2094); playback already falls back to a null sink. With the card (the
/// default, #2269) the mic is card 0's capture, as on stock. API 29's HAL is the older
/// `audio.primary.goldfish`, which doesn't read the switch; API 31 has the card, and later images
/// virtio-snd.
fn simulated_mic(api: Option<u32>, hda: bool) -> bool {
    api == Some(30) && !hda
}

/// Whether `-allow-host-audio` asks for something the Intel HDA card can't do yet: its capture
/// stream has no host microphone source (#2269), only injected audio or silence.
#[cfg(any(boots, test))]
fn hda_ignores_host_audio(hda: bool, opts: &Opts) -> bool {
    hda && opts.allow_host_audio && !opts.no_audio
}

/// Intel HDA (ICH6 with QEMU's duplex codec) as ALSA card 0, as stock gives API 29, 30 and 31 (its
/// `-soundhw hda`; the images don't enable `VirtioSndCard`, and 29 and 30 have no virtio-snd
/// driver). Without a card 0, API 31's ranchu audio HAL aborts (`!mSource`) and restarts each time
/// something opens the mic (#2094), and API 29's audio service crashes (#6080). Never beside virtio-snd.
/// `EMU_INTEL_HDA=0` leaves it out, `1` adds it to any other image without virtio-snd.
fn intel_hda(avd: &Avd, virtio_snd: bool, hda_override: Option<&str>) -> bool {
    let fits = !virtio_snd;
    match hda_override {
        Some("0" | "off" | "no") => false,
        Some("1" | "on" | "yes") => fits,
        _ => fits && matches!(avd.api_level(), Some(29..=31)),
    }
}

/// The modem of `-phone-number`, `-no-sim` and `-timezone`. The number is an international one
/// whatever was typed, as stock writes it: `-phone-number 5551234567` shows as `+5551234567`.
#[cfg_attr(not(boots), allow(dead_code))]
pub fn modem_setup(opts: &Opts) -> emu_vmm::telephony::ModemSetup {
    emu_vmm::telephony::ModemSetup {
        number: opts.guest.phone_number.as_ref().map(|n| format!("+{n}")),
        no_sim: opts.guest.no_sim,
        zone: guest_zone(opts),
    }
}

/// The guest's time zone: `-timezone`'s, else the host's.
fn guest_zone(opts: &Opts) -> Option<String> {
    let host = || {
        let link = std::fs::read_link("/etc/localtime").ok()?;
        Some(link.to_str()?.split("zoneinfo/").nth(1)?.to_string())
    };
    opts.guest.timezone.clone().or_else(host)
}

#[cfg(boots)]
impl Instance {
    /// `-delay-adb`: holds adb clients from now (a boot starting) until the guest reports boot
    /// completed, and returns the listener to open then; None without the flag.
    fn delay_adb(&self, opts: &Opts) -> Option<std::sync::Arc<emu_vmm::pipe::adb::AdbListener>> {
        opts.delay_adb.then(|| {
            self.adb.hold();
            self.adb.clone()
        })
    }
}

/// The guest's `ro.serialno` unless `-android-serialno` says otherwise.
const DEFAULT_SERIALNO: &str = "EMULATOR0EMURS0";

/// The guest's memory: `-memory`, else the AVD's, which `-lowram` takes without the padding a small
/// one gets.
fn guest_ram_bytes(avd: &Avd, opts: &Opts) -> u64 {
    match opts.memory_mb {
        Some(mb) => mb << 20,
        None if opts.guest.low_ram => avd.configured_ram_bytes(),
        None => avd.ram_bytes(),
    }
}

/// The PCI or platform devices whose partitions init links in `/dev/block/by-name`.
const BOOT_DEVICES: &str = "androidboot.boot_devices";

const CAMERA_HQ_EDGE: &str = "androidboot.qemu.camera_hq_edge_processing";

fn bootconfig(avd: &Avd, opts: &Opts, graphics: bool) -> BootConfig {
    let (w, h, _density) = avd.lcd();
    // `-lowram`: the heap stock sizes by the memory it leaves alone.
    let heap = if opts.guest.low_ram { guest_flags::heap_mb(guest_ram_bytes(avd, opts) >> 20) } else { 576 };
    let mut bc = BootConfig::new();
    bc.set("androidboot.hardware", "ranchu")
        .set(BOOT_DEVICES, if avd.is_x86_64() { emu_vmm::layout::x86::BOOT_DEVICES } else { "a003600.virtio_mmio" })
        .set("androidboot.qemu", "1")
        .set("androidboot.qemu.avd_name", avd.name.as_str())
        .set("androidboot.serialno", opts.serialno.as_deref().unwrap_or(DEFAULT_SERIALNO))
        .set("androidboot.veritymode", "enforcing")
        .set("androidboot.dalvik.vm.heapsize", format!("{heap}m"))
        .set("androidboot.logcat", logcat_filter(avd, opts))
        .set("androidboot.qemu.skin", format!("{w}x{h}"))
        .set("androidboot.qemu.vsync", avd.vsync_hz().to_string())
        .set("androidboot.qemu.settings.system.screen_off_timeout", "2147483647")
        .set("androidboot.opengles.version", "196609");
    if !opts.camera_hq_edge {
        // Stock turns the camera HAL's high quality edge processing off unless asked for it.
        bc.set(CAMERA_HQ_EDGE, "0");
    }
    if opts.shell {
        // `-shell`: init starts its `console` service on this tty (stock 37.2.13 sets the same).
        bc.set("androidboot.console", if avd.is_x86_64() { "ttyS0" } else { "ttyAMA0" });
    }
    if graphics {
        if pipe_gles(avd) {
            // The GLES encoder over the goldfish pipe, no virtio-gpu (see `pipe_gles`), with
            // stock's bootconfig for it. Images without bootconfig get it as `qemu.gltransport`.
            bc.set("androidboot.hardware.gltransport", "pipe");
            if takes_bootconfig(avd) {
                bc.set("androidboot.qemu.gltransport.name", "pipe").set("androidboot.qemu.gltransport.drawFlushInterval", "800");
            }
        } else {
            // gfxstream over virtio-gpu: GLES through the pipe stream, Vulkan and ANGLE through
            // address-space graphics, both on the host renderer.
            bc.set("androidboot.hardware.gltransport", "virtio-gpu-asg");
        }
        bc.set("androidboot.hardware.vulkan", "ranchu");
        // API 34+: guest GLES through ANGLE on the guest's Vulkan, so every context uses
        // address-space graphics: with `emulation` GLES rides the virtio-gpu pipe stream,
        // whose blocking reads serialize all processes on one queue (API 34+ boots took
        // 14–28 s with ANRs, against 5–8 s on ANGLE). Below API 34 the images' ANGLE aborts
        // SurfaceFlinger, and API 34's own ANGLE (except google-xr's) draws a black screen, so they
        // get the GLES encoder (`emulation`), as stock runs them ([`default_egl`]).
        // EMU_GUEST_EGL overrides either default.
        for (k, v) in guest_graphics(&guest_egl(avd), AngleImage::of(avd, HostClass::HOST)) {
            bc.set(k, v);
        }
    }
    if opts.no_boot_anim {
        bc.set("androidboot.debug.sf.nobootanimation", "1");
    }
    // A round screen (boot.prop's `ro.emulator.circular`), as stock tells the guest.
    if avd.circular() {
        bc.set("androidboot.emulator.circular", "1");
    }
    // A Pixel Fold image's device states for its hinge, as stock sends them.
    if let Some(states) = crate::fold::guest_device_states(avd) {
        bc.set("androidboot.qemu.device_state", states);
    }
    for (k, v) in avd.vbmeta_params() {
        bc.set(k, v);
    }
    // Pre-authorize the host's adb key, like the stock emulator.
    if let Some(dir) = emu_avd::adbkey::android_dir()
        && let Ok(key) = std::fs::read_to_string(dir.join("adbkey.pub"))
    {
        bc.set("androidboot.qemu.adb.pubkey", key.trim());
    }
    bc
}

/// The CAs simee declared for the AVD's image (`<avd>/simee/system-ca/`, #713) as this boot's
/// patch over the system disk, or why the boot goes without them; None when none is declared.
/// `image` is the system image this boot reads.
fn system_ca(avd: &Avd, image: &Path) -> Option<std::result::Result<emu_avd::system_ca::Patch, String>> {
    let (certs, problems) = emu_avd::system_ca::declared(&avd.dir);
    if certs.is_empty() {
        return (!problems.is_empty()).then(|| Err(problems.join("; ")));
    }
    Some(emu_avd::system_ca::for_image(avd, image, &certs))
}

/// The system image a boot reads: `-system` (or `-image`), else the AVD's (#3592). Only read: a
/// boot's writes to it stay in memory, as stock's do (it attaches the system image read-only).
fn system_image(avd: &Avd, opts: &Opts) -> PathBuf {
    opts.images.system.clone().unwrap_or_else(|| avd.system_image())
}

/// Whether `avd` starts from a golden's clone the drive doesn't have yet (`emu_avd::golden_clone`), after
/// making it whole again if the host restarted since. A `-read-only` start, which writes no disk and
/// holds no lock, puts it on the drive first, unless another emu is doing so.
#[cfg(boots)]
fn goldens_clone(avd: &Avd, dir: &Path, read_only: bool) -> Result<bool> {
    use emu_avd::golden_clone::{Found, Settled, found};
    if read_only {
        if found(dir) != Found::Nothing {
            let lock = emu_avd::Unlocking(File::create(dir.join("instance.lock"))?);
            if lock.try_lock().is_ok() {
                goldens_env(avd).finish_clone(avd)?;
            }
        }
        return Ok(found(dir) == Found::Whole);
    }
    match goldens_env(avd).settle_clone(avd)? {
        Settled::Again(golden) => {
            eprintln!("emu: the host stopped before '{}' was all on its drive: made it again from the golden {golden}", avd.name);
        }
        Settled::NoGolden => {
            eprintln!(
                "emu: warning: the host stopped before '{}' was all on its drive, and its image has no golden now: it starts with a first boot",
                avd.name
            );
        }
        Settled::Nothing | Settled::Whole => {}
    }
    Ok(found(dir) == Found::Whole)
}

/// Where `avd`'s image keeps its goldens.
#[cfg(boots)]
fn goldens_env(avd: &Avd) -> emu_avd::Env {
    let mut env = emu_avd::Env::from_env();
    if let Some(sdk) = &avd.sdk_root {
        env.sdk_root = Some(sdk.clone());
    }
    env
}

/// The user data disk a boot uses: `-data`, else `<avd>/simee/userdata.img` (#3592).
fn userdata_image(avd: &Avd, opts: &Opts) -> PathBuf {
    opts.images.data.clone().unwrap_or_else(|| emu_avd::state_dir(&avd.dir).join("userdata.img"))
}

/// The cache disk a boot uses: `-cache`, else `<avd>/simee/cache.img` (#3592).
fn cache_image(avd: &Avd, opts: &Opts) -> PathBuf {
    opts.images.cache.clone().unwrap_or_else(|| emu_avd::state_dir(&avd.dir).join("cache.img"))
}

/// The disk that holds user data's encryption key: `-encryption-key`, else
/// `<avd>/simee/encryptionkey.img` (#3592).
fn key_image(avd: &Avd, opts: &Opts) -> PathBuf {
    opts.images.encryption_key.clone().unwrap_or_else(|| emu_avd::state_dir(&avd.dir).join("encryptionkey.img"))
}

/// What to say when `-<flag>` asked for `asked` bytes and the disk was already there with `len`:
/// emu gives a size only to a disk it makes. (Stock grows the user data disk to a larger size.)
#[cfg_attr(not(boots), allow(dead_code))]
fn kept_size(flag: &str, asked: Option<u64>, len: u64) -> Option<String> {
    let mb = |bytes: u64| bytes >> 20;
    asked
        .filter(|a| *a != len)
        .map(|a| format!("-{flag} {}: the disk is there already and keeps its {} MB (-wipe-data makes a new one)", mb(a), mb(len)))
}

/// The SD card a boot attaches: `-sdcard`'s file, for an AVD with `hw.sdCard=yes` (#3592).
fn sdcard_image(avd: &Avd, opts: &Opts) -> Option<PathBuf> {
    opts.images.sdcard.clone().filter(|_| avd.has_sdcard())
}

/// `path` with its symlinks resolved; a missing file's directory resolved and its name kept.
#[cfg_attr(not(boots), allow(dead_code))]
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Err(e) };
            let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
            Ok(std::fs::canonicalize(dir)?.join(name))
        }
        Err(e) => Err(e),
    }
}

/// `-data F` checked before a boot writes it in place or `-wipe-data` deletes it (#3592): F with
/// its symlinks resolved, or why emu refuses it. Stock's own files are never written: anything
/// inside the SDK (an image's `userdata.img`), stock's files in the AVD's directory (outside
/// `simee/`: `userdata-qemu.img`, `*.qcow2`, `cache.img`, ...), and a file with stock's
/// `<F>.qcow2` overlay beside it, whose base must not change under it.
#[cfg_attr(not(boots), allow(dead_code))]
fn checked_disk(avd: &Avd, flag: &str, data: &Path) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    let f = resolved(data).with_context(|| format!("-{flag} {}", data.display()))?;
    let root = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let refuse = |why: String| -> anyhow::Result<PathBuf> {
        let shown = if f.as_path() == data { f.display().to_string() } else { format!("{} ({})", data.display(), f.display()) };
        anyhow::bail!("-{flag} {shown}: {why}; emu writes -{flag} in place, so copy the file elsewhere (or boot with -read-only)")
    };
    for sdk in avd.sdk_root.iter().chain([&avd.sysdir]) {
        if f.starts_with(root(sdk)) {
            return refuse(format!("is inside the Android SDK ({})", sdk.display()));
        }
    }
    if f.starts_with(root(&avd.dir)) && !f.starts_with(root(&emu_avd::state_dir(&avd.dir))) {
        return refuse(format!("is the stock emulator's file in AVD '{}' ({}), which simee never writes", avd.name, avd.dir.display()));
    }
    let mut overlay = f.clone().into_os_string();
    overlay.push(".qcow2");
    if Path::new(&overlay).exists() {
        return refuse(format!("the stock emulator's overlay {} is based on it", Path::new(&overlay).display()));
    }
    Ok(f)
}

/// Where the locks of `-data`, `-cache`, `-encryption-key` and `-sdcard` files live: one per file, named by
/// its resolved path's hash, beside the
/// console port claims, so instances of different AVDs see each other's.
#[cfg_attr(not(boots), allow(dead_code))]
fn disk_lock_dir() -> PathBuf {
    emu_avd::port_lock_dir().map_or_else(|| std::env::temp_dir().join("simee-data-locks"), |d| d.with_file_name("data-locks"))
}

/// Takes `-<flag>` file `f`'s lock in `dir` (`f` resolved, [`checked_disk`]), held until the file is
/// dropped or the process exits, so two instances never write one disk. The lock is
/// a separate file: Windows' locks are mandatory and would stop the disk's own I/O.
#[cfg_attr(not(boots), allow(dead_code))]
fn lock_disk(dir: &Path, flag: &str, f: &Path) -> anyhow::Result<std::fs::File> {
    use anyhow::Context as _;
    // FNV-1a: stable across builds, so every emu names one file's lock the same.
    let hash =
        f.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{hash:016x}.lock"));
    // Not truncated: another instance may hold it.
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    if lock.try_lock().is_err() {
        anyhow::bail!("-{flag} {}: another emulator instance is using it (use -read-only to start another instance)", f.display());
    }
    Ok(lock)
}

#[cfg_attr(not(boots), allow(dead_code))]
/// What `-wipe-data` removes from `<avd>/simee/` besides the user data disk: `-writable-system`'s
/// copies and their source records, as stock 37.2.13 starts its `system.img.qcow2` and
/// `vendor.img.qcow2` over (#3593).
const WIPED: [&str; 6] = ["cache.img", "encryptionkey.img", "system.img", "vendor.img", "system.img.source", "vendor.img.source"];

#[cfg(boots)]
/// `-wipe-data` in `dir` (`<avd>/simee/`): `disks` (the user data, cache and key disks
/// this boot uses, which flags may name, #3592), [`WIPED`],
/// and the partial copies a killed first writable boot left (`.system.img.partial-<pid>-<n>`,
/// [`emu_avd::golden::clone_file_atomic`]).
fn wipe(dir: &Path, disks: &[PathBuf]) -> Result<()> {
    let partial = |name: &str| [".system.img.partial", ".vendor.img.partial"].iter().any(|p| name.starts_with(p));
    let leftovers = std::fs::read_dir(dir)
        .with_context(|| format!("listing {}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(partial))
        .map(|e| e.path());
    let wiped: Vec<PathBuf> = disks.iter().cloned().chain(WIPED.iter().map(|f| dir.join(f))).collect();
    for p in wiped.into_iter().chain(leftovers) {
        if p.symlink_metadata().is_ok() {
            std::fs::remove_file(&p).with_context(|| format!("removing {}", p.display()))?;
        }
    }
    Ok(())
}

#[cfg(boots)]
/// What identifies the image a writable copy was made from: its path (`-system`'s file, #3592, or
/// the SDK's), then its size and modification time. A new SDK revision (or anything else that
/// rewrites the image) changes the second line; another `-system` file changes the first.
fn source_stamp(image: &Path) -> Result<String> {
    let meta = std::fs::metadata(image).with_context(|| format!("reading {}", image.display()))?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    Ok(format!("source {}\nsize {} mtime {}.{:09}\n", canonical(image).display(), meta.len(), mtime.as_secs(), mtime.subsec_nanos()))
}

/// `path` with its symlinks resolved, or as given when it can't be.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `copy`'s record file (`<copy>.source`).
fn source_record(copy: &Path) -> PathBuf {
    copy.with_file_name(format!("{}.source", copy.file_name().and_then(|n| n.to_str()).unwrap_or("copy")))
}

/// The image a writable copy's record says it was made from: its `source` line, or `own` (the
/// AVD's image) for a record written before `-system` existed (#3593's, size and time only).
fn recorded_source(record: &str, own: &Path) -> PathBuf {
    record.lines().next().and_then(|l| l.strip_prefix("source ")).map_or_else(|| canonical(own), PathBuf::from)
}

/// Whether `copy` was made from `image` (`own` being the AVD's image): true when its record says
/// so, and when it has none (a copy from before records, which adopts the current source).
fn copied_from(copy: &Path, image: &Path, own: &Path) -> bool {
    std::fs::read_to_string(source_record(copy)).map_or(true, |had| recorded_source(&had, own) == canonical(image))
}

#[cfg(boots)]
/// `-writable-system`'s copy of `image` at `copy` (#3593), `own` being the AVD's own image: made at
/// the first such boot, with the source's [`source_stamp`] beside it (`<copy>.source`). A later
/// boot keeps the copy, which holds the guest's writes; when the source changed since (a new SDK
/// revision), it still boots the copy and answers a warning that says so and how to start over. A
/// copy of another image (`-system` names a different file, #3592) is copied again when `replace`
/// (the boot holds the AVD's lock), dropping the guest's writes, and answers a warning that says
/// so; a `-read-only` boot leaves it to the instance that may be using it and boots `image`
/// itself ([`BootPlan::new`]). A copy made before records existed adopts the current source's.
fn writable_copy(image: &Path, own: &Path, copy: &Path, replace: bool) -> Result<Option<String>> {
    let record = source_record(copy);
    let stamp = source_stamp(image)?;
    let clone = || -> Result<()> {
        emu_avd::golden::clone_file_atomic(image, copy).with_context(|| format!("copying {} for -writable-system", image.display()))?;
        std::fs::write(&record, &stamp).with_context(|| format!("writing {}", record.display()))
    };
    if !copy.exists() {
        clone()?;
        return Ok(None);
    }
    match std::fs::read_to_string(&record) {
        Ok(had) if had == stamp => Ok(None),
        Ok(had) if recorded_source(&had, own) != canonical(image) => {
            let was = recorded_source(&had, own);
            if !replace {
                return Ok(Some(format!(
                    "{} was copied from {}, not {}; -read-only boots {} itself and leaves the copy",
                    copy.display(),
                    was.display(),
                    image.display(),
                    image.display()
                )));
            }
            std::fs::remove_file(&record).with_context(|| format!("removing {}", record.display()))?;
            std::fs::remove_file(copy).with_context(|| format!("removing {}", copy.display()))?;
            clone()?;
            Ok(Some(format!(
                "{} was copied from {}; copied it again from {} (the guest's earlier system writes are gone)",
                copy.display(),
                was.display(),
                image.display()
            )))
        }
        Ok(_) => Ok(Some(format!(
            "{} changed since {} was copied from it; booting the copy, which keeps the guest's system writes \
             (-wipe-data starts it over from the new image)",
            image.display(),
            copy.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::write(&record, &stamp).with_context(|| format!("writing {}", record.display()))?;
            Ok(None)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", record.display())),
    }
}

/// `-writable-system`'s images (#3593): (the image the copy starts from, the AVD's own image, the
/// AVD's copy in `<avd>/simee/`) for the system and vendor disks. The copy starts from `-system`'s
/// and `-vendor`'s files when given (#3592), else the AVD's; it is an APFS clone of the image,
/// made at the first such boot.
fn writable_images(avd: &Avd, opts: &Opts) -> [(PathBuf, PathBuf, PathBuf); 2] {
    let dir = emu_avd::state_dir(&avd.dir);
    [
        (system_image(avd, opts), avd.system_image(), dir.join("system.img")),
        (opts.images.vendor.clone().unwrap_or_else(|| avd.vendor_image()), avd.vendor_image(), dir.join("vendor.img")),
    ]
}

/// The writes a boot lays over the system disk's in-memory copy: the declared CAs' patch, then
/// the image's vendor fixes. None when neither has any.
fn system_patch(
    ca: Option<&std::result::Result<emu_avd::system_ca::Patch, String>>,
    vendor: Option<&std::result::Result<emu_avd::vendor_fix::Patch, String>>,
) -> Option<std::sync::Arc<DiskPatch>> {
    let mut writes: DiskPatch = ca.and_then(|r| r.as_ref().ok()).map(|p| p.writes.clone()).unwrap_or_default();
    writes.extend(vendor.and_then(|r| r.as_ref().ok()).map(|p| p.writes.clone()).unwrap_or_default());
    (!writes.is_empty()).then(|| std::sync::Arc::new(writes))
}

/// [`BootPlan::init`] for `ramdisk`, `var` being `EMU_INIT_WAIT`'s value. A ramdisk that isn't there is [`BootPlan::missing`]'s to say.
fn first_stage_init(avd: &Avd, ramdisk: &Path, var: Option<&str>) -> Option<std::result::Result<emu_avd::init_wait::Init, String>> {
    if !avd.is_x86_64() || !takes_bootconfig(avd) {
        return None;
    }
    let ramdisk = std::fs::read(ramdisk).ok()?;
    Some(emu_avd::init_wait::for_boot(&ramdisk, var, avd.get(emu_avd::init_wait::CONFIG_KEY)))
}

/// The host ANGLE backend for a boot that shouldn't use Metal, if any; `ANGLE_DEFAULT_PLATFORM`
/// overrides it either way. SwiftShader:
/// - for an API 29 image's first boot. There a guest `glClear` reaches ANGLE's Metal clear with
///   a color attachment whose texture is gone and faults; gfxstream's exception handler retries
///   the load forever under ANGLE's global lock, and every render thread stops behind it (#94).
///   Stock renders a headless first boot with ANGLE on SwiftShader too. Later boots (user data
///   exists) and API 30 run on Metal.
/// - when the renderer runs without GL (`without_gl`, `emu_vmm::runs_without_gl`): nothing
///   draws with the host's GLES then, but gfxstream still opens ANGLE's display at init and makes
///   one context, and on Metal that context waits for ANGLE's built-in shader library to compile:
///   about 4.3 s whenever Metal's shader cache misses (a new emu path, a macOS update, an evicted
///   cache), and the boot waits for the init (#70). On SwiftShader the display takes about 30 ms
///   and compiles nothing.
#[cfg_attr(not(hv_hvf), allow(dead_code))]
fn host_angle(api: Option<u32>, first_boot: bool, without_gl: bool) -> Option<&'static str> {
    (without_gl || (first_boot && api == Some(29))).then_some("swiftshader")
}

/// What `-verbose` says when a boot runs on KosmicKrisp ([`host_gpu_icd`]).
#[cfg_attr(not(hv_hvf), allow(dead_code))]
const KOSMICKRISP_NOTICE: &str = "emu: API 35 draws its UI with Skia GL on the guest's ANGLE: host Vulkan is KosmicKrisp, \
     which compiles the pipelines MoltenVK refuses (#412; ANDROID_EMU_VK_ICD=moltenvk overrides)";

/// The host-GPU Vulkan driver for `avd` with guest GLES `egl`: KosmicKrisp when the guest's UI
/// draws with Skia GL on its own ANGLE on API 35 (phones, Automotive 35) and the renderer ships
/// it (`kosmickrisp`), else MoltenVK; `asked` (`ANDROID_EMU_VK_ICD`) picks either by name. That
/// ANGLE asks for vertex inputs whose numeric type differs from the shader's (a float format for
/// a `uvec2` input), which Vulkan allows and Metal refuses: under MoltenVK each such pipeline
/// fails to compile (15,303 `Render pipeline compile failed` on one API 34 boot) and the draw is
/// lost. KosmicKrisp compiles them. API 34 has the same stack, but on KosmicKrisp its screen
/// stays blank (guest `screencap` all white, host frame all black, #495), while MoltenVK still
/// draws most of it, so API 34 (phones, TV, Automotive, google-xr) stays on MoltenVK;
/// `ANDROID_EMU_VK_ICD=kosmickrisp` runs it on KosmicKrisp. API 34 images without `GuestAngle`
/// default to the GLES encoder now ([`default_egl`], #1290), so this applies to them only with
/// `EMU_GUEST_EGL=angle`. API 36 and newer draw their UI with
/// Skia on Vulkan and API 30 to 33 with the GLES encoder; they stay on MoltenVK. The selection
/// is by API level as well as by the missing `VulkanVirtualQueue` tag: an API 36 image without
/// it (Wear OS 36) stays on MoltenVK until a device check shows KosmicKrisp draws it. See
/// docs/research/api34-moltenvk.md.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg_attr(not(hv_hvf), allow(dead_code))]
fn host_gpu_icd(avd: &Avd, egl: &str, kosmickrisp: bool, asked: Option<&str>) -> emu_gfxstream::Icd {
    let api_35 = avd.api_level() == Some(35);
    let ui_gl_on_angle = api_35 && egl == "angle" && takes_bootconfig(avd) && !AngleImage::of(avd, HostClass::HOST).virtual_queue;
    emu_gfxstream::gpu_icd(ui_gl_on_angle, kosmickrisp, asked)
}

/// The driver a host-GPU boot runs: `picked` ([`host_gpu_icd`]), except that KosmicKrisp needs
/// its probe (`kosmickrisp`, run only then) to pass; otherwise MoltenVK, with the notice saying
/// why. An unclear probe (a timeout, a crash) isn't cached, so the next boot probes again.
#[cfg(hv_hvf)]
fn checked_host_icd(
    picked: emu_gfxstream::Icd,
    kosmickrisp: impl FnOnce() -> crate::vkprobe::Verdict,
) -> (emu_gfxstream::Icd, Option<String>) {
    use crate::vkprobe::Verdict;
    use emu_gfxstream::Icd;
    if picked != Icd::KosmicKrisp {
        return (picked, None);
    }
    match kosmickrisp() {
        Verdict::Pass => (Icd::KosmicKrisp, None),
        Verdict::Fail => (Icd::MoltenVk, Some("emu: KosmicKrisp didn't come up here; using MoltenVK".into())),
        Verdict::Died(why) | Verdict::Unclear(why) => {
            (Icd::MoltenVk, Some(format!("emu: KosmicKrisp's probe {why}; using MoltenVK for this boot (the next boot probes again)")))
        }
    }
}

/// The guest draws with ANGLE on its Vulkan (an image that boots on bootconfig, its GLES ANGLE),
/// so the renderer can run without GL (`emu_vmm::GpuSpec::vulkan_only`). Images without
/// bootconfig have no ANGLE: their GLES is the encoder, on the host's GL.
fn guest_on_angle(avd: &Avd) -> bool {
    guest_egl(avd) == "angle" && takes_bootconfig(avd)
}

/// Why emu can't run this AVD's image yet, if it can't ([`pick::too_old`]), and what to do.
pub fn unsupported(avd: &Avd) -> Option<String> {
    let why = pick::too_old(avd.api_level())?;
    Some(format!(
        "{}: {why}. emu runs API 29 and newer; create the AVD from a newer image (`emu -provision 36`), or boot this one with the SDK's emulator",
        avd.name
    ))
}

/// Why the hypervisor (arm64 guests only) can't run this AVD's image, if it can't: an x86_64
/// image would otherwise fail at the kernel load as "not an arm64 kernel Image" (#2366). Names
/// the `emu -provision` that fetches the same API level and tag for arm64.
#[cfg_attr(not(hv), allow(dead_code))]
pub fn wrong_arch(avd: &Avd) -> Option<String> {
    if !avd.is_x86_64() {
        return None;
    }
    let fix = crate::provision::provision_command(&avd.sysdir.with_file_name("arm64-v8a").to_string_lossy()).map_or_else(
        || "create the AVD from an arm64-v8a image".to_owned(),
        |c| format!("`{c}` tries to fetch an arm64 image (if Google publishes it), then create the AVD from it"),
    );
    Some(format!("{}: x86_64 images run in simee only on an x86_64 Linux host; this host boots arm64 images: {fix}", avd.name))
}

/// Whether `EMU_ALLOW_OLD_IMAGES` lets an unsupported image boot anyway.
pub fn allow_old_images() -> bool {
    std::env::var("EMU_ALLOW_OLD_IMAGES").is_ok_and(|v| v == "1")
}

/// The kernel command line stock gives images without `AndroidbootProps2` (API 30 and older,
/// whose kernels lack bootconfig), from the same entries: `androidboot.qemu.*` as `qemu.*`, the
/// few properties bootconfig renamed back to their `qemu.*` names, the rest as they are. Init
/// splits the command line on spaces without quoting, so a value with a space (the adb key) is
/// left out; those images' adbd doesn't read it. Several boot devices are a list with commas, which
/// is how init reads them here. ANGLE isn't on these images: GLES is the
/// image's own `emulation` driver (`qemu.gles=1`).
fn legacy_cmdline(bc: &BootConfig, graphics: bool) -> String {
    let mut out = vec!["android.qemud=1".to_string(), "qemu.encrypt=1".to_string()];
    if graphics {
        out.push("qemu.gles=1".to_string());
    }
    for (k, v) in bc.entries() {
        if k == BOOT_DEVICES {
            out.push(format!("{k}={}", v.split_whitespace().collect::<Vec<_>>().join(",")));
            continue;
        }
        if v.contains(char::is_whitespace) || k == "androidboot.hardwareegl" || ANGLE_UI_KEYS.contains(&k.as_str()) {
            continue;
        }
        let key = match k.as_str() {
            "androidboot.qemu" => "qemu".to_string(),
            "androidboot.dalvik.vm.heapsize" => "qemu.dalvik.vm.heapsize".to_string(),
            guest_flags::CHECK_JNI => guest_flags::CHECK_JNI_LEGACY.to_string(),
            "androidboot.opengles.version" => "qemu.opengles.version".to_string(),
            // These images' GLES encoder has no address-space graphics: stock gives them the
            // goldfish pipe.
            "androidboot.hardware.gltransport" => {
                out.push("qemu.gltransport=pipe".to_string());
                continue;
            }
            _ => match k.strip_prefix("androidboot.qemu.") {
                Some(rest) => format!("qemu.{rest}"),
                None => k.clone(),
            },
        };
        out.push(format!("{key}={v}"));
    }
    out.join(" ")
}

/// `line`, a legacy command line, with `-append-userspace-opt`'s entries as they were typed: each
/// replaces an earlier one of the same name, as in stock. One whose value has a space can't be
/// carried and is left out, said on stderr.
fn with_userspace_opts(line: &str, opts: &[(String, String)]) -> String {
    let mut words: Vec<String> = line.split(' ').map(str::to_owned).collect();
    for (k, v) in opts {
        if v.contains(char::is_whitespace) {
            eprintln!("emu: -append-userspace-opt {k}: this image's command line can't carry a value with a space; left out");
            continue;
        }
        words.retain(|w| w.split('=').next() != Some(k.as_str()));
        words.push(format!("{k}={v}"));
    }
    words.join(" ")
}

/// `qemu.cmdline` for images without a logcat console (API 30 and older): their
/// `goldfish-logcat` runs `logcat -Q`, which takes its filter and destination from this property
/// (SELinux keeps it from `/proc/cmdline`), as stock sets it: `androidboot.logcat=<filter>` and
/// `androidboot.consolepipe=qemu_pipe,pipe:logcat`. logcat stops the filter at the first space
/// and splits it on commas, so the filter's spaces become commas. The property isn't read-only,
/// so its value is at most [`PROP_VALUE_MAX`] bytes and a longer one isn't set at all (logcat -Q
/// then exits quietly): a filter that doesn't fit becomes `*:V`, every tag, which does.
fn logcat_pipe_cmdline(filter: &str) -> String {
    let line = |f: &str| format!("androidboot.logcat={f} androidboot.consolepipe=qemu_pipe,pipe:logcat");
    let full = line(&filter.split_whitespace().collect::<Vec<_>>().join(","));
    if full.len() <= PROP_VALUE_MAX { full } else { line("*:V") }
}

/// The longest value bionic stores for a property that isn't `ro.` (`PROP_VALUE_MAX` less the
/// NUL).
const PROP_VALUE_MAX: usize = 91;

/// The guest's GLES driver: `EMU_GUEST_EGL` if set, else [`pick::guest_egl`]. Under ANGLE no guest
/// process uses the host's GL, so the renderer runs without it
/// (`emu_vmm::GpuSpec::vulkan_only`).
fn guest_egl(avd: &Avd) -> String {
    std::env::var("EMU_GUEST_EGL").unwrap_or_else(|_| pick::guest_egl(avd, HostClass::HOST).into())
}

/// Whether API 34's phones, Wear OS and Automotive draw on their ANGLE on this host.
const ANGLE_34: bool = pick::angle_34(HostClass::HOST);

/// Why a guest can't have its graphics on this host ([`host_gl_missing`], [`emu_avd::gpu::renderer_gap`]): a
/// setting that takes it off ANGLE, or what is wrong when its image draws on it. None when it can.
pub fn no_gl_for(avd: &Avd) -> Option<NoGl> {
    host_gl_missing(avd).then(|| {
        // Without `-feature`, which `AngleImage` would read as the image's own answer.
        let shipped = Avd { features: Default::default(), ..avd.clone() };
        let image = AngleImage::of(&shipped, HostClass::HOST);
        let default = default_egl(avd.api_level(), image, ANGLE_34);
        let var = std::env::var("EMU_GUEST_EGL").ok();
        asked_off_angle(var.as_deref(), avd.feature_override("GuestAngle"), default)
            .map_or_else(|| (if image.glasses { NoGl::Kind } else { NoGl::Image })(own_angle_fault(avd.api_level(), image)), NoGl::Asked)
    })
}

/// The feature that takes a guest off ANGLE, and the two places that can name it (`Opts::load`).
const ANGLE_OFF: &str = "-GuestAngle (in -feature or ANDROID_EMULATOR_FEATURES)";

/// The setting that takes a guest off its own ANGLE, which would draw (`default`: [`default_egl`]'s answer without it):
/// `var` is `EMU_GUEST_EGL`, `feature` what this launch says of `GuestAngle`.
fn asked_off_angle(var: Option<&str>, feature: Option<bool>, default: &str) -> Option<&'static str> {
    match (var, feature) {
        _ if default != "angle" => None,
        (Some(var), _) => (var != "angle").then_some("EMU_GUEST_EGL"),
        (None, off) => (off == Some(false)).then_some(ANGLE_OFF),
    }
}

/// What a boot on x86-64 Linux says when the image's videos won't play in it. The image's allocator records no format for a decoded
/// picture, so emu has to fix the allocator, or the Vulkan driver on API 34's phones (`fixed`: [`software_vendor_fixed`]) or the decoder stops ([`software_renderer_features`]).
/// API 34's images that ask for ANGLE themselves (google-xr) have another allocator.
#[cfg(any(soft, test))]
fn video_gap(api: Option<u32>, image: AngleImage, fixed: bool, ephemeral: bool) -> Option<String> {
    if fixed || !(api == Some(35) || api == Some(34) && !image.guest_angle) {
        return None;
    }
    let why = if ephemeral {
        "emu has no fix for this build of the image's graphics files"
    } else {
        "emu fixes the image's graphics files only in a system disk whose writes are discarded: drop -writable-system"
    };
    Some(format!("videos won't play on this boot (#5317): {why}"))
}

/// The bootconfig keys [`guest_graphics`] adds for ANGLE guests: what the UI draws with and the
/// ANGLE features it hides. Images without bootconfig (the legacy command line) have no ANGLE.
const ANGLE_UI_KEYS: [&str; 4] = [
    "androidboot.debug.hwui.renderer",
    "androidboot.debug.renderengine.backend",
    "androidboot.hardware.angle_feature_overrides_disabled",
    "androidboot.hardware.angle_feature_overrides_enabled",
];

/// SurfaceFlinger's RenderEngine on images whose HWUI [`guest_graphics`] moves to Vulkan: Skia on
/// Vulkan in its own thread, as stock gives a `GuestAngle` guest, except on a build in
/// [`pick::VK_BGRA_BROKEN_BUILDS`], which keeps the images' default (`init.ranchu.rc`), Skia GL, since
/// there on Vulkan the BGRA_8888 buffers Glasses Core posts abort it (#1476, #2232).
fn renderengine(image: AngleImage) -> &'static str {
    if image.vk_bgra_broken { "skiaglthreaded" } else { "skiavkthreaded" }
}

/// The bootconfig entries for a guest GLES driver `egl` on `image`. Under ANGLE they are what
/// stock 37.2 gives a `GuestAngle` guest on such an image (its `/proc/bootconfig` with
/// `-feature GuestAngle` on API 36, and on google-xr 34, which enables it):
/// - with `VulkanVirtualQueue`, the UI toolkit (HWUI) draws with Skia on the guest's Vulkan
///   (`skiavk`), not Skia GL on ANGLE on that Vulkan: Skia GL on ANGLE on MoltenVK leaves some
///   apps' buffers fully transparent (Gboard's keyboard was a blank panel; docs/android.md,
///   "Gboard's blank keyboard"). SurfaceFlinger's RenderEngine is Skia on Vulkan
///   (`skiavkthreaded`) as stock's, except on the one build whose guest Vulkan driver refuses
///   an image of external format `AR24` ([`renderengine`]): Skia's Vulkan import knows no
///   BGRA_8888, so it imports such a buffer by its external format, and there SurfaceFlinger
///   aborts ("Failed to create a valid texture ... format:5") on the BGRA buffers Glasses Core
///   posts once it streams to paired glasses (#1476), so that build keeps Skia GL;
/// - with `GuestAngle` alone, HWUI stays Skia GL (`skiagl`) and RenderEngine is the image's;
/// - with either, ANGLE hides its non-conformant `exposeN*` extensions.
///
/// Images with neither keep their own choice: API 35 phones and Automotive run on ANGLE where
/// stock wouldn't, and stock gives them no `GuestAngle` keys to copy (API 34 images without
/// `GuestAngle` take the GLES encoder by default, #1290). The GLES
/// encoder (`EMU_GUEST_EGL=emulation`) gets none, as stock without `GuestAngle`.
fn guest_graphics(egl: &str, image: AngleImage) -> Vec<(&'static str, String)> {
    let mut out = vec![("androidboot.hardwareegl", egl.to_string())];
    if egl != "angle" {
        return out;
    }
    let [hwui, renderengine_key, overrides_disabled, overrides_enabled] = ANGLE_UI_KEYS;
    if image.virtual_queue {
        out.extend([(hwui, "skiavk".to_string()), (renderengine_key, renderengine(image).to_string())]);
    } else if image.guest_angle {
        out.push((hwui, "skiagl".to_string()));
    } else {
        return out;
    }
    out.extend([(overrides_disabled, "exposeN*".to_string()), (overrides_enabled, String::new())]);
    out
}

/// Whether the renderer offers a graphics queue family with more than one queue
/// (`VulkanVirtualQueue`, `emu_vmm::GpuSpec::virtual_queue`), which HWUI on Vulkan needs: only
/// when the guest is on ANGLE (so [`guest_graphics`] gives it `skiavk`) and its image
/// advertises the feature.
#[cfg_attr(not(boots), allow(dead_code))]
fn virtual_queue(egl: &str, image: AngleImage) -> bool {
    egl == "angle" && image.virtual_queue
}

/// The renderer features `avd`'s image asks for in its `advancedFeatures.ini`, turned on as
/// stock turns them on (`sim_core::image_features::FROM_IMAGE`): the YUV cache for images that
/// list `YUVCache`, whose mapper aborts reading YUV buffers back without it (#1519), except
/// google-xr images (`sim_core::image_features::NO_YUV_CACHE_TAG`).
#[cfg_attr(not(boots), allow(dead_code))]
fn image_renderer_features(avd: &Avd) -> Vec<&'static str> {
    sim_core::image_features::renderer_features_for(&avd.image_tags(), |name| avd.image_feature(name) == Some(true))
}

/// The renderer features turned off because `avd`'s image has a feature list without them
/// (`sim_core::image_features::ONLY_IF_LISTED`), as on API 30 (#3275).
#[cfg_attr(not(boots), allow(dead_code))]
fn image_renderer_features_off(avd: &Avd) -> Vec<&'static str> {
    sim_core::image_features::renderer_features_off(|name| avd.image_feature(name) == Some(false))
}

/// [`image_renderer_features`] for the x86 board. A guest on ANGLE before API 36 goes without the
/// YUV cache unless this boot fixes its allocator (`fixed`, `sim_core::vendor_fix`): unfixed, the
/// allocator gives a decoded frame's YV12 buffer no format ANGLE can import, so SurfaceFlinger aborts
/// and the display restarts, where without the cache only the decoder crashes (#4723). A guest on the
/// GLES encoder imports nothing: it keeps the cache, which its decoder needs (#6013).
#[cfg_attr(not(soft), allow(dead_code))]
fn software_renderer_features(avd: &Avd, fixed: bool) -> Vec<&'static str> {
    let mut features = image_renderer_features(avd);
    if !fixed && guest_on_angle(avd) && avd.api_level().is_some_and(|api| api < 36) {
        features.retain(|&f| f != "YuvCache");
    }
    features
}

/// Whether the x86 board's boot of `plan` fixes the image's allocator or, on the API 34 phones, its Vulkan driver, which the YUV
/// cache needs.
#[cfg_attr(not(soft), allow(dead_code))]
fn software_vendor_fixed(plan: &BootPlan) -> bool {
    use sim_core::vendor_fix::{ALLOCATOR_YV12_API35_X86, ALLOCATOR_YV12_CAR34_X86, YV12_COLORS_API34};
    let fixes = [ALLOCATOR_YV12_API35_X86.what, ALLOCATOR_YV12_CAR34_X86.what, YV12_COLORS_API34];
    system_is_ephemeral(plan) && matches!(&plan.vendor_fix, Some(Ok(p)) if p.fixed.iter().any(|f| fixes.contains(f)))
}

/// Whether the guest's writes to the system disk are discarded: only then does this
/// boot's fix count as one ([`software_vendor_fixed`], `video_gap`).
fn system_is_ephemeral(plan: &BootPlan) -> bool {
    plan.disks.iter().any(|d| d.serial == "system" && d.mode == DiskMode::Ephemeral)
}

/// What the stock host hands `qemu-props` at boot, then `-prop`'s: one of those replaces an
/// earlier entry of the same name in place, so the guest sees each name once. The zone is
/// `-timezone`'s, else the host's; a `-lowram` guest of `ram_bytes` small enough is told so.
fn boot_props(avd: &Avd, opts: &Opts, ram_bytes: u64) -> Vec<(String, String)> {
    let mut props = avd.qemu_props();
    if let Some(zone) = guest_zone(opts) {
        props.push(("qemu.timezone".to_string(), zone));
    }
    if opts.guest.low_ram && ram_bytes >> 20 <= guest_flags::LOW_RAM_MAX_MB {
        props.push(("ro.config.low_ram".to_string(), "true".to_string()));
    }
    for (k, v) in &opts.props {
        match props.iter_mut().find(|(name, _)| name == k) {
            Some(entry) => entry.1 = v.clone(),
            None => props.push((k.clone(), v.clone())),
        }
    }
    props
}

/// Gives the host an adb key before a boot when it has none (#5662), so that the guest gets it on its first boot
/// (`androidboot.qemu.adb.pubkey`). Only real boots call it: a dry run writes nothing.
#[cfg(boots)]
pub fn ensure_adb_key() {
    let Some(dir) = emu_avd::adbkey::android_dir() else { return };
    match emu_avd::adbkey::AdbKey::ensure_public(&dir) {
        Ok(false) => {}
        Ok(true) => {
            eprintln!("emu: wrote {}, which the host didn't have, so that this device trusts its adb", dir.join("adbkey.pub").display())
        }
        Err(e) => eprintln!("emu: warning: this device may say unauthorized to adb: the host has no adb key and making one failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use emu_avd::{Env, NewAvd};

    use super::*;

    #[test]
    fn dns_servers_are_addresses_and_one_that_does_not_resolve_is_left_out() {
        let said = std::cell::RefCell::new(Vec::new());
        let of = |s: &[&str]| {
            let servers: Vec<String> = s.iter().map(|s| s.to_string()).collect();
            super::dns_servers(&servers, |m| said.borrow_mut().push(m)).iter().map(|a| a.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(of(&["1.1.1.1", "127.0.0.1:5353", "2606:4700::1111"]), ["1.1.1.1:53", "127.0.0.1:5353", "[2606:4700::1111]:53"]);
        assert_eq!(of(&["localhost"]), ["127.0.0.1:53"]);
        assert!(of(&[]).is_empty() && said.borrow().is_empty());
        // `.invalid` never resolves (RFC 2606).
        assert_eq!(of(&["none.invalid", "8.8.8.8"]), ["8.8.8.8:53"]);
        assert_eq!(said.borrow().len(), 1);
        assert!(of(&["none.invalid"]).is_empty());
        assert!(said.borrow().last().is_some_and(|m| m.contains("the host's")));
    }

    #[test]
    fn the_flags_proxy_wins_over_the_variables_and_a_bad_one_is_none() {
        let at = |flag, var| super::http_proxy(flag, var).map(|p| p.addr.to_string());
        assert_eq!(at(Some("http://127.0.0.1:8888"), Some("127.0.0.1:1")).as_deref(), Some("127.0.0.1:8888"));
        assert_eq!(at(None, Some("http://127.0.0.1:3128/")).as_deref(), Some("127.0.0.1:3128"));
        assert_eq!(at(Some("nonsense"), None), None);
        assert_eq!(at(None, Some("")), None);
        assert_eq!(at(None, None), None);
    }

    #[test]
    fn tcpdump_captures_from_the_start_and_refuses_a_file_that_is_not_a_capture() {
        let path = std::env::temp_dir().join(format!("simee-tcpdump-{}.pcap", std::process::id()));
        let opts = Opts { tcpdump: Some(path.clone()), ..Default::default() };
        let flows = nat_flows(&opts).expect("starts");
        assert!(flows.capture.stop());
        std::fs::write(&path, b"a disk image").expect("write");
        let e = nat_flows(&opts).expect_err("refused");
        assert!(format!("{e:#}").contains("not a capture"), "{e:#}");
        std::fs::remove_file(&path).expect("clean");
        assert!(!nat_flows(&Opts::default()).expect("none").capture.stop());
    }

    /// A fallback says what was passed over: where the fork is the default and isn't installed, a
    /// boot runs Google's and the plan line says why.
    #[test]
    fn renderer_why_names_what_was_passed_over() {
        let mut c = emu_sdk::renderer::Choice {
            lib64: PathBuf::from("/sdk/emulator/lib64"),
            source: emu_sdk::renderer::Source::SdkPackage,
            reason: "the SDK's emulator package, r37.3.10".into(),
            skipped: Vec::new(),
        };
        assert_eq!(renderer_why(&c), "the SDK's emulator package, r37.3.10");
        c.skipped.push("the gfxstream fork release is preferred but not installed (emu -provision-renderer)".into());
        assert_eq!(
            renderer_why(&c),
            "the SDK's emulator package, r37.3.10; passed over: the gfxstream fork release is preferred but not installed (emu -provision-renderer)"
        );
    }

    /// An SDK with one image per form factor (its tag, `build.prop` and `advancedFeatures.ini`
    /// as the real images have them) and an AVD made from each the way `emu -create-avd` does.
    struct Sdk {
        root: PathBuf,
        env: Env,
    }

    impl Drop for Sdk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn sdk(tag: &str) -> Sdk {
        let root = std::env::temp_dir().join(format!("emu-plan-{tag}-{}", std::process::id()));
        let sdk = root.join("sdk");
        let images: [(&str, &str, &str); 7] = [
            ("android-36/google_apis/arm64-v8a", "ro.product.name=sdk_gphone64_arm64\n", "VirtioSndCard = on\nVulkanVirtualQueue = on\n"),
            ("android-36/android-wear-signed/arm64-v8a", "", "VirtioSndCard = on\n"),
            ("android-34/android-tv/arm64-v8a", "", "VirtioSndCard = on\n"),
            ("android-34-ext9/android-automotive/arm64-v8a", "ro.product.name=sdk_car_arm64\n", "VirtioSndCard = on\n"),
            ("android-34/google-xr/arm64-v8a", "", "GuestAngle = on\nVirtioDualModeMouse = on\nYUVCache = on\n"),
            ("android-36/ai-glasses/arm64-v8a", "", "VirtioSndCard = on\nXrStatusLed = on\nVulkanVirtualQueue = on\nYUVCache = on\n"),
            ("android-36/default/x86_64", "ro.product.name=sdk_phone64_x86_64\n", "VirtioSndCard = on\nVulkanVirtualQueue = on\n"),
        ];
        for (dir, build_prop, features) in images {
            let d = sdk.join("system-images").join(dir);
            std::fs::create_dir_all(&d).expect("image dir");
            for f in ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img"] {
                std::fs::write(d.join(f), b"x").expect("image file");
            }
            if !build_prop.is_empty() {
                std::fs::write(d.join("build.prop"), build_prop).expect("build.prop");
            }
            std::fs::write(d.join("advancedFeatures.ini"), features).expect("features");
            std::fs::write(d.join("VerifiedBootParams.textproto"), "param: \"androidboot.vbmeta.size=6592\"\n").expect("vbmeta");
        }
        std::fs::write(sdk.join("system-images/android-36/ai-glasses/arm64-v8a/kernel_cmdline.txt"), "8250.nr_uarts=1\n").expect("cmdline");
        let env = Env { sdk_root: Some(sdk.clone()), avd_home: root.join("avd") };
        for (name, dir) in [
            ("phone", "android-36/google_apis/arm64-v8a"),
            ("watch", "android-36/android-wear-signed/arm64-v8a"),
            ("tv", "android-34/android-tv/arm64-v8a"),
            ("car", "android-34-ext9/android-automotive/arm64-v8a"),
            ("headset", "android-34/google-xr/arm64-v8a"),
            ("glasses", "android-36/ai-glasses/arm64-v8a"),
            ("x86", "android-36/default/x86_64"),
        ] {
            env.create_avd(&NewAvd::for_image(name, &format!("system-images/{dir}"))).expect("create");
        }
        Sdk { root, env }
    }

    /// Adds an image of `api` (with `features` as its `advancedFeatures.ini`) and an AVD on it.
    fn add_image(s: &Sdk, name: &str, api: u32, features: &str) {
        add_image_for(s, name, api, "arm64-v8a", features);
    }

    fn add_image_for(s: &Sdk, name: &str, api: u32, abi: &str, features: &str) {
        let rel = format!("system-images/android-{api}/default/{abi}");
        let d = s.root.join("sdk").join(&rel);
        std::fs::create_dir_all(&d).expect("image dir");
        for f in ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img"] {
            std::fs::write(d.join(f), b"x").expect("image file");
        }
        std::fs::write(d.join("source.properties"), format!("AndroidVersion.ApiLevel={api}\n")).expect("source.properties");
        std::fs::write(d.join("advancedFeatures.ini"), features).expect("features");
        s.env.create_avd(&NewAvd::for_image(name, &rel)).expect("create");
    }

    #[test]
    fn an_x86_64_image_that_emulates_16k_pages_is_known_by_its_command_line() {
        let s = sdk("pages");
        let cmdline = |dir: &str| s.root.join("sdk/system-images").join(dir).join("kernel_cmdline.txt");
        let pages = |name: &str| {
            let p = guest_pages(&s.env.load(name).expect("avd"));
            (p.size, p.maps_at_start)
        };
        for (name, api, abi) in [("x86-15", 35, "x86_64"), ("x86-16", 36, "x86_64"), ("arm", 37, "arm64-v8a")] {
            add_image_for(&s, name, api, abi, "");
            assert_eq!(pages(name), (4096, true), "{name} says nothing");
            std::fs::write(cmdline(&format!("android-{api}/default/{abi}")), "8250.nr_uarts=1 clocksource=pit page_shift=14\n")
                .expect("cmdline");
        }
        assert_eq!(pages("x86-15"), (16384, false));
        assert_eq!(pages("x86-16"), (16384, true));
        for (api, maps_at_start) in [("36.1", true), ("37.2", true), ("35.1", false), ("CANARY", false)] {
            let props = cmdline("android-36/default/x86_64").with_file_name("source.properties");
            std::fs::write(props, format!("AndroidVersion.ApiLevel={api}\n")).expect("source.properties");
            assert_eq!(pages("x86-16"), (16384, maps_at_start), "{api}");
        }
        assert_eq!(pages("arm"), (4096, true), "arm64 kernels have real 16 KiB pages");
    }

    #[test]
    fn the_renderer_offers_the_yuv_features_an_image_lists() {
        let s = sdk("yuv");
        // ai-glasses 36 and the canary phones list YUVCache but not YUV420888toNV21 (#1519).
        add_image(&s, "yuv-cache", 36, "HostComposition = on\nYUVCache = on\nVulkanVirtualQueue = on\n");
        add_image(&s, "both", 35, "YUVCache = on\nYUV420888toNV21 = on\n");
        add_image(&s, "neither", 34, "YUVCache = off\nGLDirectMem = on\n");
        let of = |name: &str| image_renderer_features(&s.env.load(name).expect("load"));
        assert_eq!(of("yuv-cache"), ["YuvCache"]);
        assert_eq!(of("both"), ["YuvCache", "Yuv420888ToNv21"]);
        assert!(of("neither").is_empty());
    }

    #[test]
    fn vulkan_sequence_numbers_are_expected_only_of_images_that_list_them() {
        let s = sdk("seqno");
        add_image(&s, "r", 30, "Vulkan = on\nVulkanIgnoredHandles = on\n");
        add_image(&s, "t", 33, "VulkanQueueSubmitWithCommands = on\n");
        let of = |name: &str| image_renderer_features_off(&s.env.load(name).expect("load"));
        assert_eq!(of("r"), ["VulkanQueueSubmitWithCommands"]);
        assert!(of("t").is_empty());
        let list = s.env.load("r").expect("load").sysdir.join("advancedFeatures.ini");
        std::fs::remove_file(list).expect("remove");
        assert!(of("r").is_empty(), "an image that says nothing keeps the renderer's defaults");
    }

    #[test]
    fn software_mode_keeps_the_yuv_cache_off_before_api_36_unless_the_allocator_is_fixed() {
        let s = sdk("yuvsoft");
        add_image(&s, "new", 36, "YUVCache = on\n");
        add_image(&s, "old", 35, "YUVCache = on\nYUV420888toNV21 = on\n");
        let of = |name: &str| software_renderer_features(&s.env.load(name).expect("load"), false);
        assert_eq!(of("new"), ["YuvCache"]);
        assert_eq!(of("old"), ["Yuv420888ToNv21"]);
        assert_eq!(software_renderer_features(&s.env.load("old").expect("load"), true), ["YuvCache", "Yuv420888ToNv21"]);
        add_image(&s, "encoder", 33, "YUVCache = on\n");
        assert_eq!(of("encoder"), ["YuvCache"], "its GLES isn't ANGLE");
        // An x86_64 image is looked at too; this one has no vendor partition to fix.
        add_image_for(&s, "x86-35", 35, "x86_64", "YUVCache = on\n");
        let mut p = plan(&s, "x86-35");
        assert!(p.x86_board.is_some());
        assert!(matches!(&p.vendor_fix, Some(Ok(none)) if none.is_empty()));
        assert!(!software_vendor_fixed(&p));
        let fixed = |what| Some(Ok(emu_avd::vendor_fix::Patch { writes: vec![(9, vec![9])], fixed: vec![what] }));
        p.vendor_fix = fixed("another fix");
        assert!(!software_vendor_fixed(&p), "only the allocator's fix counts");
        for fix in [
            sim_core::vendor_fix::ALLOCATOR_YV12_API35_X86,
            sim_core::vendor_fix::ALLOCATOR_YV12_CAR34_X86,
            sim_core::vendor_fix::YV12_COLORS_WEAR34_X86,
        ] {
            p.vendor_fix = fixed(fix.what);
            assert!(software_vendor_fixed(&p), "{}", fix.what);
        }
        let system = p.disks.iter_mut().find(|d| d.serial == "system").expect("system");
        system.mode = DiskMode::Persistent;
        assert!(!software_vendor_fixed(&p), "-writable-system's own copy takes no overlay");
    }

    #[test]
    fn google_xr_images_keep_the_yuv_cache_off() {
        let s = sdk("yuvxr");
        let of = |name: &str| image_renderer_features(&s.env.load(name).expect("load"));
        assert_eq!(of("glasses"), ["YuvCache"]);
        assert!(of("headset").is_empty(), "google-xr lists YUVCache but stays off");
    }

    #[test]
    fn images_without_bootconfig_get_stocks_legacy_command_line() {
        let s = sdk("legacy");
        add_image(&s, "q", 29, "GLAsyncSwap = on\n");
        add_image(&s, "s", 33, "AndroidbootProps2 = on\n");

        // The 4.14 kernel would take a bootconfig block after the ramdisk as junk and panic.
        let q = plan(&s, "q");
        assert!(q.bootconfig.entries().is_empty(), "{:?}", q.bootconfig.entries());
        let words: Vec<&str> = q.cmdline.split(' ').collect();
        assert!(!words.contains(&"bootconfig"), "{}", q.cmdline);
        // As the stock emulator passes them to the same API 29 image.
        for w in [
            "android.qemud=1",
            "qemu.encrypt=1",
            "androidboot.hardware=ranchu",
            "androidboot.boot_devices=a003600.virtio_mmio",
            "qemu=1",
            "qemu.avd_name=q",
            "qemu.dalvik.vm.heapsize=576m",
            "qemu.opengles.version=196609",
            "qemu.vsync=60",
            "qemu.camera_hq_edge_processing=0",
            "qemu.settings.system.screen_off_timeout=2147483647",
        ] {
            assert!(words.contains(&w), "{w} missing from {}", q.cmdline);
        }
        assert!(!q.cmdline.contains("androidboot.qemu"), "{}", q.cmdline);
        // logcat -Q's filter and pipe (#38), silent without -logcat.
        let cmdline_prop = |p: &BootPlan| p.boot_props.iter().find(|(k, _)| k == "qemu.cmdline").map(|(_, v)| v.clone());
        assert_eq!(cmdline_prop(&q).as_deref(), Some("androidboot.logcat=*:S androidboot.consolepipe=qemu_pipe,pipe:logcat"));
        let tags = Opts { logcat: Some("ActivityManager:I  *:S".into()), ..Opts::default() };
        let q_tags = BootPlan::new(&s.env.load("q").expect("load"), &tags, None);
        assert_eq!(
            cmdline_prop(&q_tags).as_deref(),
            Some("androidboot.logcat=ActivityManager:I,*:S androidboot.consolepipe=qemu_pipe,pipe:logcat")
        );

        let first: Vec<&str> = q.boot_props.iter().take(2).map(|(k, _)| k.as_str()).collect();
        assert_eq!(first, ["qemu.cmdline", "qemu.logcat"], "logcat -Q's property before the start that runs it");

        let new = plan(&s, "s");
        assert_eq!(cmdline_prop(&new), None, "bootconfig images have a logcat console");
        assert_eq!(new.bootconfig.get("androidboot.qemu.avd_name"), Some("s"));
        assert!(new.cmdline.split(' ').any(|w| w == "bootconfig") && !new.cmdline.contains("qemu.avd_name"), "{}", new.cmdline);
        let phone = plan(&s, "phone");
        assert_eq!(phone.bootconfig.get("androidboot.hardware"), Some("ranchu"), "no API level or flag: taken as new");
        assert_eq!(new.bootconfig.get(CAMERA_HQ_EDGE), Some("0"));
        let hq = BootPlan::new(&s.env.load("s").expect("load"), &opts("-camera-hq-edge"), None);
        assert_eq!(hq.bootconfig.get(CAMERA_HQ_EDGE), None, "stock leaves it out with the flag");
    }

    fn opts(line: &str) -> Opts {
        crate::args::parse(line.split_whitespace().map(String::from)).expect("parse")
    }

    /// The flags that go to init (#3595), under the names stock 37.2.13 gives them on an image with
    /// bootconfig and on one without.
    #[test]
    fn guest_flags_reach_init_by_bootconfig_or_the_legacy_command_line() {
        let s = sdk("guest-flags");
        add_image(&s, "new", 36, "AndroidbootProps2 = on\n");
        add_image(&s, "old", 30, "");
        for (flag, new, old) in [
            ("-selinux permissive", "androidboot.selinux=permissive", "androidboot.selinux=permissive"),
            ("-selinux disabled", "androidboot.selinux=permissive", "androidboot.selinux=permissive"),
            ("-bootchart 10", "androidboot.bootchart=10", "androidboot.bootchart=10"),
            ("-dalvik-vm-checkjni", "androidboot.dalvik.vm.checkjni=1", "android.checkjni=1"),
            ("-append-userspace-opt androidboot.foo=a=b", "androidboot.foo=a=b", "androidboot.foo=a=b"),
            ("-append-userspace-opt androidboot.qemu.foo=1", "androidboot.qemu.foo=1", "androidboot.qemu.foo=1"),
        ] {
            let has = |name: &str, line: &str, entry: &str| {
                let p = BootPlan::new(&s.env.load(name).expect("load"), &opts(line), None);
                let bootconfig = p.bootconfig.entries().iter().any(|(k, v)| format!("{k}={v}") == entry);
                (bootconfig, p.cmdline.split(' ').any(|w| w == entry))
            };
            assert_eq!(has("new", flag, new), (true, false), "{flag}");
            assert_eq!(has("old", flag, old), (false, true), "{flag}");
            assert_eq!((has("new", "", new), has("old", "", old)), ((false, false), (false, false)), "{flag} is off by default");
        }
        let p = BootPlan::new(&s.env.load("new").expect("load"), &opts("-append-userspace-opt androidboot.qemu.vsync=30"), None);
        assert_eq!(p.bootconfig.get("androidboot.qemu.vsync"), Some("30"), "an entry of emu's own is replaced");
        let pairs = |all: &[(&str, &str)]| all.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect::<Vec<_>>();
        assert_eq!(
            with_userspace_opts(
                "qemu=1 qemu.vsync=60",
                &pairs(&[("foo", "1"), ("qemu.vsync", "30"), ("foo", "2"), ("bar", "x y"), ("e", "")])
            ),
            "qemu=1 qemu.vsync=30 foo=2 e="
        );
    }

    #[test]
    fn timezone_flag_wins_over_the_hosts_and_prop_over_both() {
        let s = sdk("guest-zone");
        let zone = |line: &str| {
            let props = BootPlan::new(&s.env.load("phone").expect("load"), &opts(line), None).boot_props;
            props.into_iter().filter(|(k, _)| k == "qemu.timezone").map(|(_, v)| v).collect::<Vec<_>>()
        };
        assert_eq!(zone("-timezone Europe/Paris"), ["Europe/Paris"]);
        assert_eq!(zone("-timezone CET"), zone(""), "not a zoneinfo path: the host's");
        assert_eq!(zone("-timezone Europe/Paris -prop qemu.timezone=Asia/Tokyo"), ["Asia/Tokyo"]);
    }

    #[test]
    fn lowram_adds_no_memory_and_sizes_the_heap_by_what_there_is() {
        let s = sdk("guest-lowram");
        let small = NewAvd { ram_mb: 512, ..NewAvd::for_image("small", "system-images/android-36/google_apis/arm64-v8a") };
        s.env.create_avd(&small).expect("create");
        let of = |line: &str| {
            let p = BootPlan::new(&s.env.load("small").expect("load"), &opts(line), None);
            let low = p.boot_props.iter().any(|(k, v)| k == "ro.config.low_ram" && v == "true");
            (p.ram_bytes >> 20, p.bootconfig.get("androidboot.dalvik.vm.heapsize").map(str::to_owned), low)
        };
        let heap = |mb: u32| Some(format!("{mb}m"));
        assert_eq!(of(""), (1024, heap(576), false));
        assert_eq!(of("-lowram"), (512, heap(128), true));
        assert_eq!(of("-lowram -memory 1024"), (1024, heap(256), false));
        assert_eq!(of("-memory 512"), (512, heap(576), false));
    }

    #[test]
    fn features_of_the_launch_win_over_the_images() {
        let s = sdk("guest-features");
        add_image(&s, "t", 36, "AndroidbootProps2 = on\nVirtioSndCard = on\nVirtioWifi = on\nVulkanVirtualQueue = on\n");
        let of = |line: &str| {
            let o = opts(line);
            let avd = o.load(&s.env, "t").expect("load");
            (BootPlan::new(&avd, &o, None), avd)
        };
        assert!(of("").0.sound && !of("-feature -VirtioSndCard").0.sound);
        // Software mode's board has no Wi-Fi radio; the plan is the same on every host.
        if std::env::var_os("EMU_VIRTIO_WIFI").is_none() {
            let radio = |line: &str| of(line).0.bootconfig.get("androidboot.qemu.virtiowifi").map(str::to_owned);
            assert_eq!((radio(""), radio("-feature VirtioWifi").as_deref()), (None, Some("1")));
        }
        if std::env::var_os("EMU_GUEST_EGL").is_none() {
            assert_eq!((guest_egl(&of("").1), guest_egl(&of("-feature -GuestAngle").1)), ("angle".into(), "emulation".into()));
        }
        assert!(!AngleImage::of(&of("-feature -VulkanVirtualQueue").1, HostClass::HOST).virtual_queue);
        assert!(AngleImage::of(&of("-feature -GuestAngle -feature GuestAngle").1, HostClass::HOST).guest_angle, "the last one wins");
    }

    #[test]
    fn the_modem_is_what_the_flags_say() {
        let of = |line: &str| {
            let m = modem_setup(&opts(line));
            (m.number, m.no_sim, m.zone)
        };
        let host = guest_zone(&Opts::default());
        assert_eq!(of(""), (None, false, host.clone()));
        assert_eq!(of("-phone-number 5551234567 -timezone Europe/Paris"), (Some("+5551234567".into()), false, Some("Europe/Paris".into())));
        assert_eq!(of("-no-sim"), (None, true, host));
    }

    /// API 29, 30 and 31 get Intel HDA as card 0, as on stock, so their HALs record from it
    /// rather than aborting (`!mSource`, #2094) or using API 30's generated mic; API 32 and later
    /// (and virtio-snd images) are unchanged.
    #[test]
    fn api_29_to_31_get_intel_hda_and_no_simulated_mic() {
        let s = sdk("hda");
        add_image(&s, "q", 29, "");
        add_image(&s, "r", 30, "");
        add_image(&s, "s", 31, "AndroidbootProps2 = on\n");
        add_image(&s, "t", 33, "AndroidbootProps2 = on\nVirtioSndCard = on\n");
        add_image(&s, "u", 34, "VirtioSndCard = on\n");
        // The shell's EMU_INTEL_HDA must not reach the test: the override is injected.
        let p = |name: &str| BootPlan::with_overrides(&s.env.load(name).expect("load"), &Opts::default(), None, false, None);
        assert_eq!((p("q").hda, p("r").hda, p("s").hda), (true, true, true));
        assert!(!p("s").sound, "API 31 has no VirtioSndCard: HDA alone, as stock");
        assert_eq!(p("s").bootconfig.get(SIMULATE_INPUT), None, "API 31 records from the card");
        for name in ["t", "u", "phone", "car", "glasses"] {
            let plan = p(name);
            assert!(!plan.hda, "{name}: unchanged");
            assert_eq!(plan.bootconfig.get(SIMULATE_INPUT), None, "{name}");
            assert!(!plan.cmdline.contains(SIMULATE_INPUT), "{name}: {}", plan.cmdline);
        }
        assert!(!p("u").hda && p("u").sound, "virtio-snd images keep virtio-snd alone");
        let switch = format!("{SIMULATE_INPUT}=1");
        assert!(!p("r").cmdline.split(' ').any(|w| w == switch), "API 30 records from the card");
        assert!(!p("q").cmdline.contains(SIMULATE_INPUT));
        assert!(p("r").devices().iter().any(|d| d.starts_with("Intel HDA")));
        // The x86 board has it too (#6080), in a slot of its own.
        add_image_for(&s, "x86-r", 30, "x86_64", "");
        assert!(p("x86-r").hda && p("x86-r").devices().iter().any(|d| d.starts_with("Intel HDA") && d.ends_with("00:18.0")));
        let off = |name: &str| BootPlan::with_overrides(&s.env.load(name).expect("load"), &Opts::default(), None, false, Some("0"));
        assert!(!off("q").hda && !off("r").hda && !off("s").hda, "EMU_INTEL_HDA=0 leaves the card out");
        // Without the card (EMU_INTEL_HDA=0) API 30 falls back to #2094's generated mic.
        assert!(simulated_mic(Some(30), false) && !simulated_mic(Some(30), true));
        assert!(!simulated_mic(Some(29), false) && !simulated_mic(None, false), "no API level: taken as new");
    }

    #[test]
    fn hda_notice_only_when_host_audio_is_asked_for_on_the_card() {
        let ask = Opts { allow_host_audio: true, ..Opts::default() };
        assert!(hda_ignores_host_audio(true, &ask));
        assert!(!hda_ignores_host_audio(false, &ask), "no card, no notice");
        assert!(!hda_ignores_host_audio(true, &Opts::default()), "host audio not asked for");
        assert!(!hda_ignores_host_audio(true, &Opts { no_audio: true, ..ask }), "-no-audio wins");
    }

    #[test]
    fn legacy_command_line_renames_graphics_and_drops_what_init_cannot_split() {
        let mut bc = BootConfig::new();
        bc.set("androidboot.hardware.gltransport", "virtio-gpu-asg")
            .set("androidboot.hardwareegl", "angle")
            .set("androidboot.qemu.adb.pubkey", "QAAAAB== user@host")
            .set("androidboot.vbmeta.size", "4352");
        for (k, v) in guest_graphics("angle", AngleImage { virtual_queue: true, guest_angle: true, ..AngleImage::default() }) {
            bc.set(k, v);
        }
        let line = legacy_cmdline(&bc, true);
        // No ANGLE on these images: neither its driver nor what the UI draws with under it.
        assert_eq!(line, "android.qemud=1 qemu.encrypt=1 qemu.gles=1 qemu.gltransport=pipe androidboot.vbmeta.size=4352");
        assert!(!legacy_cmdline(&bc, false).contains("qemu.gles"));

        // The x86 board has two boot devices. Without them init links no partition by name, and restarts (#6013).
        bc.set(BOOT_DEVICES, emu_vmm::layout::x86::BOOT_DEVICES);
        let line = legacy_cmdline(&bc, true);
        assert!(line.ends_with(" androidboot.boot_devices=pci0000:00/0000:00:03.0,pci0000:00/0000:00:06.0"), "{line}");
    }

    #[test]
    fn renderengine_stays_on_gl_only_for_the_build_whose_vulkan_cant_import_bgra() {
        let s = sdk("renderengine");
        add_image(&s, "p37", 37, "AndroidbootProps2 = on\nVulkanVirtualQueue = on\n");
        let dir = s.root.join("sdk/system-images/android-37/default/arm64-v8a");
        let choice = |build_prop: Option<&str>| {
            match build_prop {
                Some(text) => std::fs::write(dir.join("build.prop"), text).expect("build.prop"),
                None => {
                    let _ = std::fs::remove_file(dir.join("build.prop"));
                }
            }
            renderengine(AngleImage::of(&s.env.load("p37").expect("load"), HostClass::HOST))
        };
        // android-37.0 google_apis r6: its guest Vulkan refuses BGRA by external format (#1476).
        assert_eq!(choice(Some("ro.system.build.id=CE2A.260420.019\nro.build.id=CE2A.260420.019\n")), "skiaglthreaded");
        assert_eq!(choice(Some("ro.system.build.id=CE2A.260420.019\n")), "skiaglthreaded");
        // r7 and r8 import it: Skia on Vulkan, as stock gives a GuestAngle guest (#2232).
        assert_eq!(choice(Some("ro.system.build.id=CE2A.260420.051.A3\nro.build.id=CE2A.260420.051.A3\n")), "skiavkthreaded");
        // A build ID that only starts with r6's is another build.
        assert_eq!(choice(Some("ro.build.id=CE2A.260420.0190\n")), "skiavkthreaded");
        // No build.prop (an image that doesn't ship one beside system.img): stock's choice.
        assert_eq!(choice(None), "skiavkthreaded");
    }

    #[test]
    fn guest_angle_draws_the_ui_with_vulkan_where_the_image_maps_it_as_stock_does() {
        let vvq = AngleImage { virtual_queue: true, ..AngleImage::default() };
        let xr = AngleImage { guest_angle: true, ..AngleImage::default() };
        let get = |egl: &str, image: AngleImage, k: &str| guest_graphics(egl, image).into_iter().find(|(key, _)| *key == k).map(|(_, v)| v);
        // An API 36 image (VulkanVirtualQueue): stock's GuestAngle bootconfig on the same image.
        assert_eq!(get("angle", vvq, "androidboot.hardwareegl").as_deref(), Some("angle"));
        assert_eq!(get("angle", vvq, "androidboot.debug.hwui.renderer").as_deref(), Some("skiavk"));
        // RenderEngine on Vulkan as stock's, except on the build whose Vulkan driver can't import
        // BGRA by external format, where Glasses Core's buffers abort it (#1476, #2232).
        assert_eq!(get("angle", vvq, "androidboot.debug.renderengine.backend").as_deref(), Some("skiavkthreaded"));
        let r6 = AngleImage { vk_bgra_broken: true, ..vvq };
        assert_eq!(get("angle", r6, "androidboot.debug.renderengine.backend").as_deref(), Some("skiaglthreaded"));
        assert_eq!(get("angle", r6, "androidboot.debug.hwui.renderer").as_deref(), Some("skiavk"));
        assert_eq!(get("angle", vvq, "androidboot.hardware.angle_feature_overrides_disabled").as_deref(), Some("exposeN*"));
        assert_eq!(get("angle", vvq, "androidboot.hardware.angle_feature_overrides_enabled").as_deref(), Some(""));
        assert!(virtual_queue("angle", vvq));
        // google-xr 34 (GuestAngle, no VulkanVirtualQueue): stock keeps HWUI on Skia GL and
        // leaves RenderEngine to the image.
        assert_eq!(get("angle", xr, "androidboot.debug.hwui.renderer").as_deref(), Some("skiagl"));
        assert_eq!(get("angle", xr, "androidboot.debug.renderengine.backend"), None);
        assert_eq!(get("angle", xr, "androidboot.hardware.angle_feature_overrides_disabled").as_deref(), Some("exposeN*"));
        assert!(!virtual_queue("angle", xr));
        // API 34 and 35 phones and Automotive advertise neither: the image's own choice.
        assert_eq!(guest_graphics("angle", AngleImage::default()), vec![("androidboot.hardwareegl", "angle".to_string())]);
        assert!(!virtual_queue("angle", AngleImage::default()));
        // The GLES encoder (EMU_GUEST_EGL=emulation) keeps the image's own choice and one
        // queue, as stock without GuestAngle does.
        for image in [vvq, xr, AngleImage::default()] {
            assert_eq!(guest_graphics("emulation", image), vec![("androidboot.hardwareegl", "emulation".to_string())]);
            assert!(!virtual_queue("emulation", image));
        }
    }

    #[test]
    fn host_angle_is_swiftshader_for_an_api_29_first_boot_and_a_renderer_without_gl() {
        assert_eq!(host_angle(Some(29), true, false), Some("swiftshader"));
        assert_eq!(host_angle(Some(29), false, false), None);
        for api in [Some(30), Some(33), Some(36), None] {
            assert_eq!(host_angle(api, true, false), None, "{api:?}");
            // Without GL nothing draws with the host's GLES, so its init cost picks the backend.
            assert_eq!(host_angle(api, true, true), Some("swiftshader"), "{api:?}");
            assert_eq!(host_angle(api, false, true), Some("swiftshader"), "{api:?}");
        }
    }

    /// arm64 Linux boots have no host GL ([`host_gl_missing`]), so they take guests on ANGLE only.
    /// Every other host boots the guests on the GLES encoder too.
    #[test]
    fn only_arm64_linux_lacks_the_host_gl_an_encoder_guest_needs() {
        let s = sdk("kvm-host-gl");
        add_image(&s, "t", 33, "AndroidbootProps2 = on\n");
        add_image(&s, "u", 34, "AndroidbootProps2 = on\n");
        add_image(&s, "w", 36, "AndroidbootProps2 = on\nVulkanVirtualQueue = on\n");
        let props = s.root.join("sdk/system-images/android-34-ext9/android-automotive/arm64-v8a/source.properties");
        std::fs::write(props, "AndroidVersion.ApiLevel=34\n").expect("source.properties");
        for (name, encoder) in [("t", true), ("u", true), ("car", !cfg!(soft)), ("w", false)] {
            let avd = s.env.load(name).expect("load");
            assert_eq!(guest_on_angle(&avd), !encoder, "{name}");
            assert_eq!(host_gl_missing(&avd), cfg!(hv_kvm) && encoder, "{name}");
        }
    }

    #[test]
    #[cfg(soft)]
    fn without_simees_lavapipe_the_software_board_runs_lavapipe_only_for_lavapipe() {
        use emu_avd::gpu::{Backend, System, resolve_on};
        let icd = |flag, config| soft_icd(resolve_on(flag, config, System::Linux).backend);
        assert_eq!(icd(Some("lavapipe"), None), emu_gfxstream::Icd::Lavapipe);
        assert_eq!(icd(None, Some("lavapipe")), emu_gfxstream::Icd::Lavapipe);
        for m in ["auto", "host", "software", "swangle", "off", "swiftshader"] {
            assert_eq!(icd(Some(m), None), emu_gfxstream::Icd::SwiftShader, "{m}");
        }
        assert_eq!(soft_icd(Backend::Host), emu_gfxstream::Icd::SwiftShader);
    }

    /// #4160: an overlay with simee's lavapipe draws on it unless SwiftShader is named or the
    /// driver's libraries are missing.
    #[test]
    #[cfg(soft)]
    fn the_software_board_defaults_to_simees_lavapipe_where_it_loads() {
        use emu_avd::gpu::Backend::{Host, Lavapipe, SwiftShader};
        let dir = std::env::temp_dir().join(format!("emu-soft-gpu-{}", std::process::id()));
        let lib64 = dir.join("lib64");
        std::fs::create_dir_all(lib64.join("vulkan")).expect("mkdir");
        for f in [emu_sdk::fork::LVP_ICD, "vulkan/vk_swiftshader_icd.json"] {
            std::fs::write(lib64.join(f), "{}").expect("manifest");
        }
        // This test's own executable is an ELF whose libraries are all here.
        std::fs::copy(std::env::current_exe().expect("exe"), lib64.join(emu_sdk::fork::LVP_LIBRARY)).expect("driver");
        let all_here = |_: &Path| Vec::new();
        let backend = |flag| renderer_driver(flag, None, Some(&lib64), all_here).0.backend;
        assert_eq!(backend(None), SwiftShader, "no marker: not simee's lavapipe");
        let marker = emu_sdk::fork::Marker {
            release: "simee-1".into(),
            asset: "a.tar.gz".into(),
            sha256: "ab".into(),
            base: "none".into(),
            lavapipe: Some(emu_sdk::fork::Lavapipe { release: "lavapipe-1".into(), asset: "l.tar.gz".into(), sha256: "cd".into() }),
        };
        std::fs::write(dir.join(emu_sdk::fork::MARKER), marker.to_string()).expect("marker");
        for m in [None, Some("auto"), Some("software"), Some("swangle"), Some("off"), Some("lavapipe")] {
            assert_eq!(backend(m), Lavapipe, "{m:?}");
        }
        assert_eq!(backend(Some("host")), Host, "by name, the GPU is probed");
        // The probe says it can't draw: what the default would run, and why.
        let fell = |why: &str| linux_drawing(Some("host"), None, &lib64, |_| Err(why.to_owned()));
        let d = fell("V3D can't share its memory");
        assert_eq!((d.choice.backend, d.host.is_none()), (Lavapipe, true));
        assert_eq!(d.notices, ["emu: -gpu host: V3D can't share its memory; running lavapipe (software Vulkan) instead"]);
        let device = emu_gfxstream::device::Device { name: "V3D 7.1.7".into(), memory: "OpaqueFd".into() };
        let d = linux_drawing(Some("host"), None, &lib64, |l| {
            assert_eq!(l, lib64);
            Ok(device.clone())
        });
        assert_eq!((d.choice.backend, d.host.as_ref()), (Host, Some(&device)));
        assert_eq!(d.notices, ["emu: -gpu host: rendering on V3D 7.1.7, memory shared as OpaqueFd"]);
        for m in [None, Some("auto"), Some("lavapipe")] {
            let d = linux_drawing(m, None, &lib64, |_| panic!("{m:?}: only -gpu host looks at the GPU"));
            assert_eq!((d.choice.backend, d.host), (Lavapipe, None));
        }
        assert_eq!(backend(Some("swiftshader")), SwiftShader);
        assert_eq!(renderer_driver(None, Some("swiftshader"), Some(&lib64), all_here).0.backend, SwiftShader);
        assert_eq!(renderer_driver(None, None, None, all_here).0.backend, SwiftShader, "no renderer");
        // A host without a library lavapipe links runs SwiftShader and names it, with nothing about Google's lavapipe.
        let without = |flag| renderer_driver(flag, None, Some(&lib64), |_| vec!["libxshmfence.so.1".into()]);
        for m in [None, Some("software")] {
            let (choice, why) = without(m);
            assert_eq!((choice.backend, choice.notice), (SwiftShader, None), "{m:?}");
            assert!(why.is_some_and(|w| w.contains("libxshmfence.so.1") && w.contains("running SwiftShader")), "{m:?}");
        }
        let (choice, why) = without(Some("lavapipe"));
        assert!(choice.backend == Lavapipe && why.is_some_and(|w| w.contains("-gpu swiftshader")), "by name: the boot stops there");
        assert_eq!(without(Some("swiftshader")), (renderer_driver(Some("swiftshader"), None, Some(&lib64), all_here).0, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_host_gpu_driver_per_api_is_kosmickrisp_only_on_api_35_where_the_ui_is_skia_gl_on_angle() {
        use emu_gfxstream::Icd::{KosmicKrisp, MoltenVk};
        let s = sdk("gpu-icd");
        // The form-factor images with the API level a real one states (the selection reads it).
        for (dir, api) in [
            ("android-36/android-wear-signed", 36),
            ("android-34/android-tv", 34),
            ("android-34-ext9/android-automotive", 34),
            ("android-34/google-xr", 34),
        ] {
            let props = s.root.join("sdk/system-images").join(dir).join("arm64-v8a/source.properties");
            std::fs::write(props, format!("AndroidVersion.ApiLevel={api}\n")).expect("source.properties");
        }
        add_image(&s, "r", 30, "");
        add_image(&s, "t", 33, "AndroidbootProps2 = on\n");
        add_image(&s, "u", 34, "AndroidbootProps2 = on\n");
        add_image(&s, "v", 35, "AndroidbootProps2 = on\n");
        add_image(&s, "w", 36, "AndroidbootProps2 = on\nVulkanVirtualQueue = on\n");
        let icd = |name: &str, kosmickrisp: bool, asked: Option<&str>| {
            let avd = s.env.load(name).expect("load");
            host_gpu_icd(&avd, default_egl(avd.api_level(), AngleImage::of(&avd, HostClass::HOST), false), kosmickrisp, asked)
        };
        // API 30 to 34 (an API 34 image without `GuestAngle`, #1290): the GLES encoder. API 35:
        // Skia GL on the guest's ANGLE, whose pipelines MoltenVK can't compile (#412), so it takes
        // KosmicKrisp. API 36: Skia on Vulkan (skiavk).
        let want = [("r", 30, MoltenVk), ("t", 33, MoltenVk), ("u", 34, MoltenVk), ("v", 35, KosmicKrisp), ("w", 36, MoltenVk)];
        let wrong: Vec<String> = want
            .iter()
            .filter(|(name, _, want)| icd(name, true, None) != *want)
            .map(|(name, api, want)| format!("API {api}: {:?}, want {want:?}", icd(name, true, None)))
            .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
        // Automotive 34, google-xr 34 and Google TV 34 draw the same way as the API 34 phone, so
        // they stay on MoltenVK with it. An API 36 image that doesn't advertise
        // VulkanVirtualQueue (Wear OS 36) stays on MoltenVK, as every API 36 image did before #412.
        for name in ["car", "headset", "tv", "watch"] {
            assert_eq!(icd(name, true, None), MoltenVk, "{name}");
        }
        // ANDROID_EMU_VK_ICD=kosmickrisp still puts API 34 (and its form factors) on KosmicKrisp
        // where the renderer ships it, for investigating #495.
        for name in ["u", "car", "headset", "tv"] {
            assert_eq!(icd(name, true, Some("kosmickrisp")), KosmicKrisp, "{name}");
            assert_eq!(icd(name, false, Some("kosmickrisp")), MoltenVk, "{name}");
        }
        // A renderer without KosmicKrisp, or ANDROID_EMU_VK_ICD=moltenvk, keeps MoltenVK.
        for (name, ..) in want {
            assert_eq!(icd(name, false, None), MoltenVk, "{name}");
            assert_eq!(icd(name, true, Some("moltenvk")), MoltenVk, "{name}");
        }
        // The GLES encoder on an API 35 image (EMU_GUEST_EGL=emulation) has no guest ANGLE.
        let v = s.env.load("v").expect("load");
        assert_eq!(host_gpu_icd(&v, "emulation", true, None), MoltenVk);
    }

    #[cfg(hv_hvf)]
    #[test]
    fn kosmickrisp_falls_back_to_moltenvk_unless_its_probe_passes() {
        use emu_gfxstream::Icd::{KosmicKrisp, MoltenVk};

        use crate::vkprobe::Verdict;
        assert_eq!(checked_host_icd(KosmicKrisp, || Verdict::Pass), (KosmicKrisp, None));
        let (icd, notice) = checked_host_icd(KosmicKrisp, || Verdict::Fail);
        assert_eq!(icd, MoltenVk);
        assert!(notice.is_some_and(|n| n.contains("using MoltenVK")));
        // A hung or crashed probe: MoltenVK for this boot, and the notice says why.
        let (icd, notice) = checked_host_icd(KosmicKrisp, || Verdict::Unclear("timed out after 10.0 s; killed pid 7".into()));
        assert_eq!(icd, MoltenVk);
        assert!(notice.is_some_and(|n| n.contains("timed out") && n.contains("using MoltenVK for this boot")));
        // MoltenVK needs no KosmicKrisp probe.
        assert_eq!(checked_host_icd(MoltenVk, || panic!("probed KosmicKrisp for a MoltenVK boot")), (MoltenVk, None));
    }

    #[test]
    fn images_below_api_34_get_the_gles_encoder() {
        // API 31–33's ANGLE gives SurfaceFlinger no EGL config on the renderer's Vulkan.
        for api in [31, 32, 33] {
            for draws_34 in [false, true] {
                let image = AngleImage { draws_34, ..AngleImage::default() };
                assert_eq!(default_egl(Some(api), image, true), "emulation", "API {api}");
            }
        }
        for api in [Some(35), Some(36), None] {
            assert_eq!(default_egl(api, AngleImage::default(), false), "angle", "{api:?}");
        }
    }

    #[test]
    fn api_34_draws_on_angle_where_the_image_asks_for_it_or_was_checked() {
        // The API 34 phone's own ANGLE draws a black screen on the renderer's Vulkan (#1290).
        assert_eq!(default_egl(Some(34), AngleImage::default(), false), "emulation");
        assert_eq!(default_egl(Some(34), AngleImage::default(), true), "emulation", "one that wasn't checked");
        let xr = AngleImage { guest_angle: true, ..AngleImage::default() };
        assert_eq!(default_egl(Some(34), xr, false), "angle", "google-xr 34 (GuestAngle) draws on ANGLE");
        // On another host and on x86-64 Linux. `known`: the image's driver is the one that was checked.
        let egls = |avd: &Avd, known: bool| {
            let image = AngleImage { draws_34: pick::draws_34(avd, || known), ..AngleImage::of(avd, HostClass::HOST) };
            [false, true].map(|on| default_egl(avd.api_level(), image, on))
        };
        // From the images' own advancedFeatures.ini, at the API level a real one states.
        let s = sdk("egl34");
        for (dir, api) in [
            ("android-36/google_apis", 36),
            ("android-34/android-tv", 34),
            ("android-34-ext9/android-automotive", 34),
            ("android-34/google-xr", 34),
        ] {
            let props = s.root.join("sdk/system-images").join(dir).join("arm64-v8a/source.properties");
            std::fs::write(props, format!("AndroidVersion.ApiLevel={api}\n")).expect("source.properties");
        }
        // Automotive and the phones only on x86-64 Linux, where they were checked (#5317).
        for (name, want, on_x86_linux) in
            [("phone", "angle", "angle"), ("tv", "emulation", "emulation"), ("car", "emulation", "angle"), ("headset", "angle", "angle")]
        {
            let avd = s.env.load(name).expect("load");
            assert_eq!(egls(&avd, true), [want, on_x86_linux], "{name}");
        }
        // The Play Store car too: its videos need a fix, which its EROFS vendor partition can have (#4729).
        let config = s.root.join("avd/car.avd/config.ini");
        let ini = std::fs::read_to_string(&config).expect("config.ini");
        let ini: String = ini.lines().filter(|l| !l.starts_with("tag.ids")).map(|l| format!("{l}\n")).collect();
        std::fs::write(&config, ini + "tag.ids=android-automotive,google_apis_playstore\n").expect("config.ini");
        let play = s.env.load("car").expect("load");
        assert!(play.is_car());
        assert_eq!(egls(&play, true), ["emulation", "angle"]);
        add_image(&s, "u", 34, "AndroidbootProps2 = on\n");
        for tags in [
            "google_apis",
            "default",
            "google_apis_playstore",
            "google_apis, google_apis_playstore",
            "android-wear",
            "android-tv",
            "google_apis,android-desktop",
        ] {
            let config = s.root.join("avd/u.avd/config.ini");
            let ini = std::fs::read_to_string(&config).expect("config.ini");
            let ini: String = ini.lines().filter(|l| !l.starts_with("tag.id")).map(|l| format!("{l}\n")).collect();
            std::fs::write(&config, format!("{ini}tag.ids={tags}\n")).expect("config.ini");
            let u = s.env.load("u").expect("load");
            let on_x86_linux = if tags.contains("tv") || tags.contains("desktop") { "emulation" } else { "angle" };
            assert_eq!(egls(&u, true), ["emulation", on_x86_linux], "{tags}");
            assert_eq!(egls(&u, false), ["emulation"; 2], "{tags}, with a driver that wasn't checked");
            assert!(!AngleImage::of(&u, HostClass::HOST).draws_34, "this image has no vendor files");
        }
    }

    #[test]
    fn a_refused_image_says_what_is_wrong_on_its_own_angle() {
        let fault = |api, image| own_angle_fault(Some(api), image);
        let plain = AngleImage::default();
        assert!(fault(33, plain).contains("can't draw Android's screen"));
        assert!(fault(36, AngleImage { glasses: true, ..plain }).contains("paired phone"));
        assert!(fault(34, plain).contains("EMU_GUEST_EGL=angle"));
    }

    #[test]
    fn a_setting_that_takes_an_image_off_its_angle_is_named() {
        let off = asked_off_angle;
        assert_eq!(off(Some("emulation"), None, "angle"), Some("EMU_GUEST_EGL"));
        assert_eq!(off(Some("emulation"), Some(false), "angle"), Some("EMU_GUEST_EGL"), "the one that wins");
        assert_eq!(off(None, Some(false), "angle"), Some(ANGLE_OFF));
        for (var, feature) in [(None, None), (None, Some(true)), (Some("angle"), Some(false))] {
            assert_eq!(off(var, feature, "angle"), None, "{var:?} {feature:?}");
        }
        // An image that can't draw on its ANGLE is refused for that, whatever was asked.
        assert_eq!(off(Some("emulation"), Some(false), "emulation"), None);
    }

    #[test]
    fn a_boot_whose_videos_wont_play_says_so() {
        let plain = AngleImage::default();
        let car = AngleImage { draws_34: true, ..plain };
        let why = video_gap(Some(34), car, false, true).expect("another build of the allocator");
        assert!(why.contains("no fix for this build"), "{why}");
        let why = video_gap(Some(34), car, false, false).expect("a system disk that keeps its writes");
        assert!(why.contains("drop -writable-system"), "{why}");
        assert!(video_gap(Some(35), plain, false, true).is_some(), "API 35 has the same allocator");
        assert_eq!(video_gap(Some(34), car, true, true), None, "fixed");
        assert_eq!(video_gap(Some(34), AngleImage { guest_angle: true, ..plain }, false, true), None, "google-xr");
        assert_eq!(video_gap(Some(36), plain, false, true), None);
    }

    #[test]
    fn display_glasses_get_the_gles_encoder_as_on_stock() {
        // Their projection client can't draw the phone's decoded stream on ANGLE (#1519).
        let s = sdk("eglglasses");
        let glasses = s.env.load("glasses").expect("load");
        let image = AngleImage::of(&glasses, HostClass::HOST);
        assert!(image.glasses && image.virtual_queue, "{image:?}");
        assert_eq!(default_egl(glasses.api_level(), image, true), "emulation");
        assert!(!virtual_queue(default_egl(glasses.api_level(), image, false), image), "one queue on the encoder");
        let phone = s.env.load("phone").expect("load");
        assert!(!AngleImage::of(&phone, HostClass::HOST).glasses);
        assert_eq!(default_egl(phone.api_level(), AngleImage::of(&phone, HostClass::HOST), false), "angle");
    }

    #[test]
    fn a_plan_with_a_renderer_tells_the_guest_its_graphics() {
        let s = sdk("graphics");
        add_image(&s, "v", 35, "AndroidbootProps2 = on\n");
        let with =
            |name: &str| BootPlan::new(&s.env.load(name).expect("load"), &Opts::default(), Some(PathBuf::from("/nonexistent/lib64")));
        let (hwui, renderengine) = ("androidboot.debug.hwui.renderer", "androidboot.debug.renderengine.backend");
        let phone = with("phone");
        assert_eq!(phone.bootconfig.get("androidboot.hardware.gltransport"), Some("virtio-gpu-asg"));
        assert!(phone.bootconfig.get("androidboot.hardwareegl").is_some());
        if guest_egl(&s.env.load("phone").expect("load")) == "angle" {
            // API 36 (VulkanVirtualQueue): HWUI and RenderEngine on Vulkan, as stock's (#2232).
            assert_eq!(phone.bootconfig.get(hwui), Some("skiavk"));
            assert_eq!(phone.bootconfig.get(renderengine), Some("skiavkthreaded"));
            assert_eq!(phone.bootconfig.get("androidboot.hardware.angle_feature_overrides_disabled"), Some("exposeN*"));
            // google-xr 34 (GuestAngle): Skia GL, as stock gives it.
            let headset = with("headset");
            assert_eq!(headset.bootconfig.get(hwui), Some("skiagl"));
            assert_eq!(headset.bootconfig.get(renderengine), None);
        }
        // API 34 and 35 images and Automotive advertise neither: none of the keys.
        for name in ["v", "tv", "car"] {
            let p = with(name);
            for k in ANGLE_UI_KEYS {
                assert_eq!(p.bootconfig.get(k), None, "{name}: {k}");
            }
        }
        let without = plan(&s, "phone");
        assert_eq!(without.bootconfig.get(hwui), None, "no renderer: the image's default");
    }

    #[test]
    fn images_below_api_29_are_refused_with_the_reason() {
        let s = sdk("old");
        add_image(&s, "p", 28, "");
        add_image(&s, "q", 29, "");
        add_image(&s, "r", 30, "");
        add_image(&s, "s", 31, "AndroidbootProps2 = on\n");
        add_image(&s, "u", 34, "AndroidbootProps2 = on\n");
        let why = |n: &str| unsupported(&s.env.load(n).expect("load"));
        let w = why("p").unwrap_or_default();
        assert!(w.starts_with("p: API 28 images") && w.contains("API 29 and newer"), "{w}");
        // API 29–32 draw through the opengles pipe (#38, #64); API 33 through translated ASG (#39).
        assert_eq!((why("q"), why("r"), why("s"), why("u")), (None, None, None, None));
        assert_eq!(why("phone"), None, "no API level: not refused");
    }

    #[test]
    fn x86_64_images_are_refused_with_the_arm64_provision_command() {
        let s = sdk("wrong-arch");
        let why = |n: &str| wrong_arch(&s.env.load(n).expect("load"));
        let w = why("x86").expect("x86_64 refused");
        assert!(w.starts_with("x86: x86_64 images"), "{w}");
        assert!(w.contains("`emu -provision 36 -tag default -abi arm64-v8a`"), "{w}");
        assert_eq!(why("phone"), None);
    }

    #[test]
    fn pipe_images_get_no_virtio_gpu() {
        let s = sdk("pipe-gles");
        add_image(&s, "q", 29, "");
        add_image(&s, "s", 31, "AndroidbootProps2 = on\n");
        add_image(&s, "s2", 32, "AndroidbootProps2 = on\n");
        add_image(&s, "t", 33, "AndroidbootProps2 = on\n");
        let gpu = Some(PathBuf::from("/renderer/lib64"));
        let with = |n: &str| BootPlan::new(&s.env.load(n).expect("load"), &Opts::default(), gpu.clone());
        let transport = |p: &BootPlan| p.bootconfig.get("androidboot.hardware.gltransport").map(str::to_string);
        let q = with("q");
        assert!(q.pipe_gles);
        assert!(q.devices().iter().any(|d| d.starts_with("goldfish pipe (opengles")), "{:?}", q.devices());
        assert!(!q.devices().iter().any(|d| d.contains("virtio-gpu")), "{:?}", q.devices());
        // API 31 and 32 (#64): their media.swcodec may not open the GPU render node, so the
        // GLES encoder in it (the gralloc mapper's CPU reads) goes over the pipe, as stock's.
        for n in ["s", "s2"] {
            let p = with(n);
            assert!(p.pipe_gles, "{n}");
            assert!(!p.devices().iter().any(|d| d.contains("virtio-gpu")), "{n}: {:?}", p.devices());
            assert_eq!(transport(&p).as_deref(), Some("pipe"), "{n}");
            assert_eq!(p.bootconfig.get("androidboot.qemu.gltransport.name"), Some("pipe"), "{n}");
        }
        // API 33 keeps virtio-gpu: its policy lets media.swcodec open the render node.
        let t = with("t");
        assert!(!t.pipe_gles);
        assert!(t.devices().iter().any(|d| d.starts_with("virtio-gpu")), "{:?}", t.devices());
        assert_eq!(transport(&t).as_deref(), Some("virtio-gpu-asg"));
    }

    #[test]
    fn prop_flags_reach_qemu_props_after_the_avds_own() {
        let s = sdk("props");
        let avd = s.env.load("phone").expect("load");
        let default = BootPlan::new(&avd, &Opts::default(), None).boot_props;
        assert!(!default.iter().any(|(k, _)| k.starts_with("ro.surface_flinger.")), "off unless asked: {default:?}");
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let opts = Opts {
            props: vec![pair("ro.surface_flinger.set_idle_timer_ms", "500"), pair("qemu.hw.mainkeys", "1"), pair("debug.sf.a", "b")],
            ..Opts::default()
        };
        let props = BootPlan::new(&avd, &opts, None).boot_props;
        // The AVD's entries keep their places; a -prop of the same name replaces the value there.
        assert_eq!(props.len(), default.len() + 2, "{props:?}");
        let at = |k: &str| props.iter().position(|(n, _)| n == k);
        assert_eq!(at("qemu.hw.mainkeys"), default.iter().position(|(n, _)| n == "qemu.hw.mainkeys"));
        assert!(props.contains(&pair("qemu.hw.mainkeys", "1")) && !props.contains(&pair("qemu.hw.mainkeys", "0")));
        assert_eq!(&props[default.len()..], [pair("ro.surface_flinger.set_idle_timer_ms", "500"), pair("debug.sf.a", "b")]);
    }

    #[test]
    fn a_logcat_filter_too_long_for_the_property_shows_every_tag() {
        let fits = logcat_pipe_cmdline("ActivityManager:I *:S");
        assert!(fits.len() <= PROP_VALUE_MAX && fits.contains("ActivityManager:I,*:S"), "{fits}");
        // 65 bytes around the filter: 26 fit, 27 don't.
        let at_cap = "A".repeat(24) + ":I";
        assert_eq!(logcat_pipe_cmdline(&at_cap).len(), PROP_VALUE_MAX);
        let long = logcat_pipe_cmdline(&("A".repeat(25) + ":I"));
        assert_eq!(long, "androidboot.logcat=*:V androidboot.consolepipe=qemu_pipe,pipe:logcat");
    }

    fn plan(s: &Sdk, name: &str) -> BootPlan {
        BootPlan::new(&s.env.load(name).expect("load"), &Opts::default(), None)
    }

    /// #6174: for the same facts `doctor`'s recommended driver, guest GLES and huge pages are what `-dry-run` says and a boot asks for.
    #[test]
    #[cfg(boots)]
    fn the_recommended_settings_are_what_a_dry_run_resolves() {
        use emu_avd::recommend::{self, Facts, Image, Place, Renderer, Source};
        let class = HostClass::HOST;
        let s = sdk("recommended");
        let name = if class.guest_abi() == "x86_64" { "x86" } else { "phone" };
        add_image_for(&s, "old", 33, class.guest_abi(), "");
        let sdk_root = s.env.sdk_root.clone().expect("sdk");
        let release = emu_sdk::fork::pin().expect("pin").release;
        let own_dir = emu_sdk::fork::dir(&sdk_root, &release);
        // Google's renderer alone, then simee's beside it, with simee's lavapipe.
        for (own, lib64) in [(false, sdk_root.join("emulator/lib64")), (true, own_dir.join("lib64"))] {
            std::fs::create_dir_all(lib64.join("vulkan")).expect("mkdir");
            for f in [emu_sdk::fork::LVP_ICD, emu_sdk::fork::SWIFTSHADER_ICD, emu_sdk::renderer::BACKEND] {
                std::fs::write(lib64.join(f), "{}").expect("a file of the renderer");
            }
            std::fs::copy(std::env::current_exe().expect("exe"), lib64.join(emu_sdk::fork::LVP_LIBRARY)).expect("driver");
            if own {
                let lavapipe = emu_sdk::fork::Lavapipe { release: "l-1".into(), asset: "l.tar.gz".into(), sha256: "cd".into() };
                let marker = emu_sdk::fork::Marker {
                    release: release.clone(),
                    asset: "a.tar.gz".into(),
                    sha256: "ab".into(),
                    base: "none".into(),
                    lavapipe: Some(lavapipe),
                };
                std::fs::write(lib64.with_file_name(emu_sdk::fork::MARKER), marker.to_string()).expect("marker");
            }
            let own_lavapipe = emu_sdk::fork::lavapipe_in(&lib64).is_some();
            assert_eq!(own_lavapipe, own);
            let avd = s.env.load(name).expect("load");
            let choice = emu_sdk::renderer::choose_lenient(&sdk_root).expect("a renderer");
            let source = if choice.source == emu_sdk::renderer::Source::Fork { Source::Fork } else { Source::Prebuilt };
            let r = recommend::recommend(&Facts {
                class,
                place: Place::Headless,
                display: false,
                cpus: Some(8),
                hypervisor: Some(Ok(())),
                own_cpu: Some(Ok(())),
                kvm: None,
                whpx: None,
                renderer: Ok(Some(Renderer {
                    source,
                    drivers: pick::Drivers { own_lavapipe, swiftshader: emu_sdk::fork::swiftshader_in(&lib64) },
                    missing: own.then(|| missing_libraries(&lib64.join(emu_sdk::fork::LVP_LIBRARY))),
                })),
                udmabuf: Ok(()),
                thp: None,
                images: [name, "old"].map(|n| Image::of(n, &s.env.load(n).expect("load"), class)).to_vec(),
                fit: None,
                overrides: Vec::new(),
                pinned: None,
                pinned_renderer: None,
            });
            let value = |key: &str| r.settings.iter().find(|s| s.key == key).map(|s| s.value.clone());
            // As a dry run and a boot make it: the renderer is their pick.
            let mut plan = BootPlan::new(&avd, &Opts::default(), renderer(&avd));
            let loads = plan.renderer.clone().expect("a renderer");
            assert_eq!(loads, lib64, "simee's where it is installed");
            assert_eq!(value("renderer_source"), Some(if own { "fork" } else { "prebuilt" }.into()));
            plan.vulkan = Some(vulkan_line(&avd, &Opts::default(), &loads));
            let gpu = value("gpu").and_then(|v| v.as_str().map(str::to_owned)).expect("gpu");
            let printed = plan.to_string();
            let line = printed.lines().find_map(|l| l.strip_prefix("vulkan    ")).expect("vulkan line");
            assert_eq!(line.split(' ').next(), Some(gpu.as_str()), "own lavapipe {own}: {line}");
            if std::env::var_os("EMU_GUEST_EGL").is_none() {
                let rows = value("guest_egl").expect("guest_egl");
                for (i, n) in [name, "old"].into_iter().enumerate() {
                    assert_eq!(rows[i]["egl"], guest_egl(&s.env.load(n).expect("load")).as_str(), "{n}");
                }
            }
            if let Some(huge) = value("huge_pages") {
                assert_eq!(huge == "on", plan.huge_pages, "what the machine is made with");
            }
        }
    }

    /// A CA simee declared for the AVD (#713): this boot's system disk gets the patch and the boot
    /// is reported unlocked; with nothing declared neither happens, and an image that can't take
    /// it boots without it, saying why.
    #[test]
    fn a_declared_ca_patches_the_system_disk_for_the_boots_that_have_it() {
        let s = sdk("system-ca");
        let avd = s.env.load("phone").expect("load");
        let system = |p: &BootPlan| p.disks.iter().find(|d| d.serial == "system").expect("system").patch.clone();
        let orange = |p: &BootPlan| p.bootconfig.get("androidboot.verifiedbootstate").map(str::to_owned);
        let normal = BootPlan::new(&avd, &Opts::default(), None);
        assert!(normal.system_ca.is_none() && system(&normal).is_none() && orange(&normal).is_none());

        emu_avd::system_ca::declare(&avd.dir, ROOT).expect("declare");
        // The test SDK's system.img is no disk at all: the boot goes without the CA.
        let refused = BootPlan::new(&avd, &Opts::default(), None);
        assert!(matches!(&refused.system_ca, Some(Err(_))) && system(&refused).is_none() && orange(&refused).is_none());
        assert!(refused.to_string().contains("system CA not added: "), "{refused}");

        let (img, _) = emu_avd::testing::system_img(&s.root, true);
        std::fs::copy(&img, avd.system_image()).expect("image");
        let plan = BootPlan::new(&avd, &Opts::default(), None);
        let patch = plan.system_ca.clone().expect("declared").expect("patched");
        assert_eq!(patch.added, ["/system/etc/security/cacerts/0297e8ef.0", "/system/etc/init/simee-ca.rc"], "API 36: the script too");
        assert_eq!(system(&plan).as_deref(), Some(&patch.writes));
        assert_eq!(orange(&plan).as_deref(), Some("orange"));
        assert!(plan.to_string().contains("system CA + /system/etc/security/cacerts/0297e8ef.0"), "{plan}");
        assert!(plan.disks.iter().filter(|d| d.serial != "system").all(|d| d.patch.is_none()));

        // Withdrawn: the next boot is the image's own again.
        emu_avd::system_ca::withdraw(&avd.dir, &sim_core::cert::Cert::parse(ROOT.as_bytes()).expect("root").sha256).expect("withdraw");
        let after = BootPlan::new(&avd, &Opts::default(), None);
        assert!(after.system_ca.is_none() && system(&after).is_none() && orange(&after).is_none());
    }

    /// The system disk carries the declared CAs' writes, then the image's vendor fixes (#1542); a
    /// part that failed adds nothing, and an image whose API level no fix is for isn't read.
    #[test]
    fn the_system_disk_carries_the_ca_patch_then_the_vendor_fixes() {
        let ca = Ok(emu_avd::system_ca::Patch { writes: vec![(1, vec![1])], added: vec![] });
        let vendor = Ok(emu_avd::vendor_fix::Patch { writes: vec![(9, vec![9, 9])], fixed: vec!["fix"] });
        let failed_ca: std::result::Result<emu_avd::system_ca::Patch, String> = Err("no room".into());
        let both = system_patch(Some(&ca), Some(&vendor)).expect("both");
        assert_eq!(*both, vec![(1, vec![1]), (9, vec![9, 9])]);
        assert_eq!(system_patch(Some(&failed_ca), Some(&vendor)).as_deref(), Some(&vec![(9, vec![9, 9])]));
        assert_eq!(system_patch(Some(&failed_ca), None), None);
        assert_eq!(system_patch(None, Some(&Ok(emu_avd::vendor_fix::Patch::default()))), None);
        assert_eq!(system_patch(None, None), None);
        let s = sdk("vendor-fix");
        let phone = plan(&s, "phone");
        assert!(phone.vendor_fix.is_none(), "API 36: no fix, the image isn't read");
        assert!(!phone.to_string().contains("vendor    fix"), "{phone}");
    }

    /// On KVM the guest's waits for the host are changed beside the other patches (#5470) only with `EMU_GUEST_WAITS=sleep`, not
    /// on a boot as shipped, and an image without the driver they are for boots as it is.
    #[test]
    fn the_guests_waits_are_changed_beside_the_other_patches() {
        let s = sdk("waits");
        let avd = s.env.load("x86").expect("load");
        let system = |p: &BootPlan| p.disks.iter().find(|d| d.serial == "system").expect("system").patch.clone();
        let mut p = BootPlan::new(&avd, &Opts::default(), None);
        assert_eq!(p.sleep_in_waits(&avd, None), Ok(false), "not asked for");
        assert_eq!(p.sleep_in_waits(&avd, Some("sleep")), Ok(false), "no vendor partition to change");
        assert_eq!(p.sleep_in_waits(&avd, Some("stock")), Ok(false));
        assert!(p.sleep_in_waits(&avd, Some("off")).is_err());
        assert!(!p.lay_over_system(Default::default()));
        assert!(!p.fill_extension_lists(&avd), "no vendor partition to change");
        assert_eq!(system(&p), None);

        let patch = |at| emu_avd::vendor_fix::Patch { writes: vec![(at, vec![1])], fixed: vec!["waits"] };
        assert!(p.lay_over_system(patch(7)) && p.lay_over_system(patch(9)));
        assert_eq!(system(&p).as_deref(), Some(&vec![(7, vec![1]), (9, vec![1])]));

        let mut shipped = BootPlan::new(&avd, &Opts { unmodified_image: true, ..Opts::default() }, None);
        assert_eq!(shipped.sleep_in_waits(&avd, Some("sleep")), Ok(false));
        assert_eq!(system(&shipped), None);
    }

    /// The guest's log goes through a port on images that have the service for it (#2720), but not on a boot as shipped, with
    /// `EMU_GUEST_LOG=stock`, or on API 30 and older, whose service is another. The other patches stay.
    #[test]
    fn the_guests_log_goes_through_a_port() {
        let s = sdk("log-port");
        let avd = s.env.load("x86").expect("load");
        let rc =
            "# a comment that is long enough to make room\nservice goldfish-logcat /system/bin/logcat -f /dev/hvc1 ${ro.boot.logcat}\n";
        let dir = s.root.join("log-port-image");
        std::fs::create_dir_all(&dir).expect("dir");
        let image = emu_avd::testing::vendor_image(&dir, "/etc/init/hw/init.ranchu.rc", rc.as_bytes());
        let plan = |opts: &Opts| {
            let mut p = BootPlan::new(&avd, opts, None);
            p.patch_source = image.clone();
            p
        };
        let system = |p: &BootPlan| p.disks.iter().find(|d| d.serial == "system").expect("system").patch.clone();
        let mut p = plan(&Opts::default());
        assert_eq!(p.log_through_a_port(&avd, Some("stock")), Ok(false));
        assert!(p.log_through_a_port(&avd, Some("hvc1")).is_err());
        assert_eq!(system(&p), None);
        p.lay_over_system(emu_avd::vendor_fix::Patch { writes: vec![(7, vec![1])], fixed: vec!["waits"] });
        assert_eq!(p.log_through_a_port(&avd, None), Ok(true));
        assert_eq!(system(&p).map(|w| (w.len(), w[0].clone())), Some((2, (7, vec![1]))));

        let mut shipped = plan(&Opts { unmodified_image: true, ..Opts::default() });
        assert_eq!(shipped.log_through_a_port(&avd, None), Ok(false));
        p.patch_source = s.root.join("none.img");
        assert_eq!(p.log_through_a_port(&avd, None), Ok(false), "an image that can't be read boots all the same");
    }

    /// sim-core's test root CA (`0297e8ef.0`).
    const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";

    #[test]
    fn debug_boot_appends_its_ramdisk_and_reports_the_boot_unlocked_for_that_boot_only() {
        let s = sdk("debugboot");
        let images = s.root.join("sdk/system-images/android-36");
        std::fs::write(
            images.join("google_apis/arm64-v8a/build.prop"),
            "ro.build.type=userdebug\nro.build.version.sdk=36\nro.build.id=F3\n",
        )
        .expect("props");
        let rel = "system-images/android-36/google_apis_playstore/arm64-v8a";
        let play = s.root.join("sdk").join(rel);
        std::fs::create_dir_all(&play).expect("image dir");
        for f in ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img"] {
            std::fs::write(play.join(f), b"x").expect("image file");
        }
        std::fs::write(play.join("build.prop"), "ro.build.type=user\nro.build.version.sdk=36\nro.build.id=D1\n").expect("props");
        s.env.create_avd(&NewAvd::for_image("play", rel)).expect("create");
        let avd = s.env.load("play").expect("load");
        let bc = |p: &BootPlan, k: &str| p.bootconfig.get(k).map(str::to_owned);

        // A normal boot sets no verified-boot state (stock sets none either) and adds nothing.
        let normal = BootPlan::new(&avd, &Opts::default(), None);
        assert!(normal.debug_boot.is_none());
        assert_eq!(bc(&normal, "androidboot.verifiedbootstate"), None);
        // `-android-serialno` is the guest's serial; without it the board's default stays.
        assert_eq!(bc(&normal, "androidboot.serialno").as_deref(), Some(DEFAULT_SERIALNO));
        let serial = Opts { serialno: Some("FARM-7".into()), ..Opts::default() };
        assert_eq!(bc(&BootPlan::new(&avd, &serial, None), "androidboot.serialno").as_deref(), Some("FARM-7"));
        // `-shell` names the console tty, as stock does; without it there is none.
        assert_eq!(bc(&normal, "androidboot.console"), None);
        let shell = Opts { shell: true, ..Opts::default() };
        assert_eq!(bc(&BootPlan::new(&avd, &shell, None), "androidboot.console").as_deref(), Some("ttyAMA0"));
        let initrd = normal.initrd().expect("initrd");
        assert!(initrd.starts_with(b"x") && initrd.ends_with(b"#BOOTCONFIG\n"), "ramdisk, then bootconfig");

        let debug = BootPlan::new(&avd, &Opts { debug_boot: true, ..Opts::default() }, None);
        assert_eq!(bc(&debug, "androidboot.verifiedbootstate").as_deref(), Some("orange"));
        let source = debug.debug_boot.clone().expect("asked").expect("matched");
        assert_eq!(source.sysdir, images.join("google_apis/arm64-v8a"));
        assert!(debug.to_string().contains("userdebug SELinux policy from"), "{debug}");
        // This fake system.img has no filesystem: the boot refuses, naming what it read.
        let err = debug.initrd().expect_err("no policy").to_string();
        assert!(err.contains("plat_sepolicy.cil") && err.contains("google_apis"), "{err}");

        // No userdebug sibling: refused before anything boots, with how to get one.
        std::fs::write(images.join("google_apis/arm64-v8a/build.prop"), "ro.build.type=user\nro.build.version.sdk=36\n").expect("props");
        let refused = BootPlan::new(&avd, &Opts { debug_boot: true, ..Opts::default() }, None);
        let err = refused.initrd().expect_err("no match").to_string();
        assert!(err.contains("emu -provision 36 -tag google_apis -abi arm64-v8a"), "{err}");
        assert!(refused.to_string().contains("-debug-boot refused"));
    }

    /// `-balloon` loads the balloon's driver at first stage from the image's own system_dlkm, with
    /// no root (#2719), and sizes free page reporting to the host's page on the command line.
    #[test]
    fn balloon_appends_the_images_driver_to_the_first_stage_module_list() {
        const KO: &[u8] = b"\x7fELF\0vermagic=6.6.66-android15-8-gd0c43a640eab-ab13812146-4k SMP preempt mod_unload aarch64\0";
        let s = sdk("balloon-driver");
        let dir = s.root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        emu_avd::testing::system_img_dlkm(&dir, &[("virtio_balloon.ko", KO), ("modules.dep", b"")]);
        let ramdisk = emu_avd::testing::ramdisk("virtio_mmio.ko\n", "/lib/modules/virtio_mmio.ko:\n");
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        let avd = s.env.load("phone").expect("load");

        // Off by default: the image's ramdisk as it is, the kernel's own reporting order.
        let normal = BootPlan::new(&avd, &Opts::default(), None);
        assert!(normal.balloon_driver.is_none());
        assert!(!normal.cmdline.contains("page_reporting"), "{}", normal.cmdline);
        assert!(normal.initrd().expect("initrd").starts_with(&ramdisk));
        // A guest on an emulated CPU gets longer timeouts, right before the bootconfig.
        let mut slow = BootPlan::new(&avd, &Opts::default(), None);
        slow.stretch_timeouts(10, "");
        let slow = slow.initrd().expect("initrd");
        let timeouts = emu_avd::slow_guest::archive(&ramdisk, 10, "").expect("read").expect("archive");
        assert_eq!(slow.len(), normal.initrd().expect("initrd").len() + timeouts.len());
        assert!(slow[ramdisk.len()..].starts_with(&timeouts));

        let plan = BootPlan::new(&avd, &Opts { balloon: true, ..Opts::default() }, None);
        assert!(plan.cmdline.contains(" page_reporting.page_reporting_order=2"), "{}", plan.cmdline);
        let driver = plan.balloon_driver.clone().expect("asked").expect("found");
        assert_eq!(driver.partition, "system_dlkm");
        assert!(plan.to_string().contains("balloon   virtio_balloon.ko from system_dlkm"), "{plan}");
        // The image's ramdisk, then the driver's archive, then the bootconfig.
        let initrd = plan.initrd().expect("initrd");
        let added = driver.archive(&ramdisk).expect("ramdisk").expect("added");
        assert!(initrd.starts_with(&ramdisk) && initrd[ramdisk.len()..].starts_with(&added));
        assert!(initrd.ends_with(b"#BOOTCONFIG\n"));
        let mut unpacked = emu_avd::debug_boot::unlz4_legacy(&ramdisk).expect("image");
        unpacked.extend(emu_avd::debug_boot::unlz4_legacy(&added).expect("added"));
        let es = sim_core::initramfs::entries(&unpacked).expect("entries");
        assert_eq!(sim_core::initramfs::file(&es, "lib/modules/modules.load"), Some(&b"virtio_mmio.ko\nvirtio_balloon.ko\n"[..]));
        assert_eq!(sim_core::initramfs::file(&es, "lib/modules/virtio_balloon.ko"), Some(KO));

        // An image without the module still boots with the balloon; the plan says why it waits.
        emu_avd::testing::system_img_dlkm(&dir, &[("modules.dep", b"")]);
        let missing = BootPlan::new(&avd, &Opts { balloon: true, ..Opts::default() }, None);
        assert!(matches!(missing.balloon_driver, Some(Err(_))));
        assert!(!missing.cmdline.contains("page_reporting"));
        assert_eq!(missing.initrd().expect("boots").len(), normal.initrd().expect("initrd").len());
        assert!(missing.to_string().contains("balloon   no driver at boot"), "{missing}");
    }

    /// An x86_64 image gets its touchscreen's driver from first-stage init too (#5643), in the GPU's
    /// archive; arm64 is left alone, and an image without the module boots with the GPU's only.
    #[test]
    fn x86_touchscreen_driver_is_appended_with_the_gpus() {
        const KO: &[u8] = b"\x7fELF\0vermagic=6.12.81-android17-0 SMP preempt mod_unload x86_64\0";
        let s = sdk("input-driver");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        let ramdisk = emu_avd::testing::ramdisk("virtio_mmio.ko\n", "/lib/modules/virtio_mmio.ko:\n");
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        let modules_load = |plan: &BootPlan| {
            let initrd = plan.initrd().expect("initrd");
            let added = &initrd[ramdisk.len()..initrd.len() - plan.bootconfig.encode().len()];
            let unpacked = emu_avd::debug_boot::unlz4_legacy(added).expect("added");
            let es = sim_core::initramfs::entries(&unpacked).expect("entries");
            String::from_utf8(sim_core::initramfs::file(&es, "lib/modules/modules.load").expect("load").to_vec()).expect("utf8")
        };
        emu_avd::testing::system_img_dlkm(&dir, &[("virtio-gpu.ko", KO), ("virtio_input.ko", KO), ("modules.dep", b"")]);
        let plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        assert!(plan.to_string().contains("input     virtio_input.ko from system_dlkm"), "{plan}");
        assert_eq!(modules_load(&plan), "virtio_mmio.ko\nvirtio-gpu.ko\nvirtio_input.ko\n");

        let arm = BootPlan::new(&s.env.load("phone").expect("load"), &Opts::default(), None);
        assert!(arm.input_driver.is_none());

        emu_avd::testing::system_img_dlkm(&dir, &[("virtio-gpu.ko", KO), ("modules.dep", b"")]);
        let plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        assert!(plan.to_string().contains("input     no driver at boot"), "{plan}");
        assert_eq!(modules_load(&plan), "virtio_mmio.ko\nvirtio-gpu.ko\n");
    }

    /// An x86_64 image gets its GPU driver from first-stage init (#4983, #5423), alone or with the
    /// balloon's in one archive; arm64 and a board without virtio-gpu get nothing; a missing module
    /// is a line on stderr and the boot goes on.
    #[test]
    fn x86_gpu_driver_is_appended_to_the_first_stage_module_list() {
        const GPU: &[u8] = b"\x7fELF\0vermagic=6.12.81-android16-6-gabc SMP preempt mod_unload x86_64\0";
        const BALLOON: &[u8] = b"\x7fELF\0vermagic=6.12.81-android16-6-gabc SMP preempt mod_unload x86_64\0";
        let dep = b"/system_dlkm/lib/modules/virtio-gpu.ko: /system_dlkm/lib/modules/virtio_dma_buf.ko\n/system_dlkm/lib/modules/virtio_dma_buf.ko:\n";
        let s = sdk("gpu-driver");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        emu_avd::testing::system_img_dlkm(
            &dir,
            &[("virtio-gpu.ko", GPU), ("virtio_dma_buf.ko", b"dma"), ("virtio_balloon.ko", BALLOON), ("modules.dep", dep)],
        );
        let ramdisk = emu_avd::testing::ramdisk("virtio_mmio.ko\n", "/lib/modules/virtio_mmio.ko:\n");
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        // The initrd as the kernel sees it, less the bootconfig block at its end.
        let modules_load = |plan: &BootPlan| {
            let initrd = plan.initrd().expect("initrd");
            let added = &initrd[ramdisk.len()..initrd.len() - plan.bootconfig.encode().len()];
            let mut unpacked = emu_avd::debug_boot::unlz4_legacy(&ramdisk).expect("image");
            unpacked.extend(emu_avd::debug_boot::unlz4_legacy(added).expect("added"));
            let es = sim_core::initramfs::entries(&unpacked).expect("entries");
            String::from_utf8(sim_core::initramfs::file(&es, "lib/modules/modules.load").expect("load").to_vec()).expect("utf8")
        };
        let plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), Some(PathBuf::from("/r/lib64")));
        assert!(plan.to_string().contains("gpu       virtio_dma_buf.ko, virtio-gpu.ko from system_dlkm"), "{plan}");
        assert_eq!(modules_load(&plan), "virtio_mmio.ko\nvirtio_dma_buf.ko\nvirtio-gpu.ko\n");

        // With the balloon's driver: one archive holding both.
        let mut both = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        both.balloon_driver = Some(emu_avd::balloon_driver::find(&dir).map_err(|e| e.to_string()));
        assert_eq!(modules_load(&both), "virtio_mmio.ko\nvirtio_balloon.ko\nvirtio_dma_buf.ko\nvirtio-gpu.ko\n");

        // arm64 is left alone: the one API 37 image tried on a Mac loads it in time (#4983).
        let arm = BootPlan::new(&s.env.load("phone").expect("load"), &Opts::default(), None);
        assert!(arm.gpu_driver.is_none());

        // An older kernel's too (#5423).
        let old = std::str::from_utf8(GPU).expect("utf8").replace("6.12.81", "6.6.66").into_bytes();
        emu_avd::testing::system_img_dlkm(&dir, &[("virtio-gpu.ko", &old), ("modules.dep", b"")]);
        let plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        assert_eq!(modules_load(&plan), "virtio_mmio.ko\nvirtio-gpu.ko\n");

        // A module missing: the plan says so and the boot goes on with the image's ramdisk.
        emu_avd::testing::system_img_dlkm(&dir, &[("modules.dep", b"")]);
        let plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        assert!(matches!(plan.gpu_driver, Some(Err(_))));
        assert!(plan.to_string().contains("gpu       no driver at boot"), "{plan}");
        assert_eq!(plan.initrd().expect("boots").len(), ramdisk.len() + plan.bootconfig.encode().len());
    }

    /// An x86_64 image's first stage boots without its 2 s wait (#4826) unless `EMU_INIT_WAIT` or the AVD says `stock`; arm64 is left alone.
    #[test]
    fn x86_init_loses_its_wait_unless_asked_not_to() {
        use emu_avd::init_wait::Init;
        let s = sdk("init-wait");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        let own = emu_avd::testing::waiting_init();
        let ramdisk = emu_avd::debug_boot::lz4_legacy(&sim_core::initramfs::archive(&[("init", &own)]));
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        let mut avd = s.env.load("x86").expect("load");
        let mut plan = BootPlan::new(&avd, &Opts::default(), None);

        plan.init = first_stage_init(&avd, &plan.ramdisk, None);
        assert!(plan.to_string().contains("init      changed in memory"), "{plan}");
        let initrd = plan.initrd().expect("initrd");
        let added = &initrd[ramdisk.len()..initrd.len() - plan.bootconfig.encode().len()];
        let cpio = emu_avd::debug_boot::unlz4_legacy(added).expect("added");
        let es = sim_core::initramfs::entries(&cpio).expect("entries");
        let init = sim_core::initramfs::file(&es, "init").expect("init");
        assert_eq!(own.iter().zip(init).filter(|(a, b)| a != b).count(), 2);

        let shipped = Some(Ok(Init::Shipped("EMU_INIT_WAIT=stock".into())));
        plan.init = first_stage_init(&avd, &plan.ramdisk, Some("stock"));
        assert_eq!(plan.init, shipped);
        assert_eq!(plan.initrd().expect("initrd").len(), ramdisk.len() + plan.bootconfig.encode().len());
        std::sync::Arc::make_mut(&mut avd.config).insert("simee.init.wait".into(), "stock".into());
        assert_eq!(first_stage_init(&avd, &plan.ramdisk, None), Some(Ok(Init::Shipped("simee.init.wait=stock".into()))));
        plan.init = first_stage_init(&avd, &plan.ramdisk, Some("no"));
        assert!(plan.initrd().expect_err("neither").to_string().contains("expected stock or short"));
        assert_eq!(first_stage_init(&s.env.load("phone").expect("load"), &plan.ramdisk, None), None);
    }

    /// Only the API 36 user build of Wear OS gets its USB properties set (#5275), in one property file with the timeouts.
    #[test]
    fn an_api_36_watch_gets_usb_properties_that_leave_adbd_alone() {
        use emu_avd::{debug_boot::unlz4_legacy, ramdisk_props::PATH, watch_adb::LINES};
        let s = sdk("watch-adb");
        let dir = |name: &str| s.root.join("sdk/system-images/android-36").join(name).join("arm64-v8a");
        let ramdisk = emu_avd::testing::ramdisk("", "");
        for name in ["android-wear-signed", "google_apis"] {
            std::fs::write(dir(name).join("ramdisk.img"), &ramdisk).expect("ramdisk");
            std::fs::write(dir(name).join("build.prop"), "ro.build.type=user\nro.build.version.sdk=36\n").expect("props");
        }
        // The property file that init finds, the last of its name, as the kernel unpacks the archives.
        let props = |p: &BootPlan| {
            let initrd = p.initrd().expect("initrd");
            let added = &initrd[ramdisk.len()..initrd.len() - p.bootconfig.encode().len()];
            let cpio = if added.is_empty() { Vec::new() } else { unlz4_legacy(added).expect("one archive") };
            let es = sim_core::initramfs::entries(&cpio).expect("entries");
            let files: Vec<_> = es.iter().filter(|e| e.name == PATH).map(|e| String::from_utf8_lossy(e.data).into_owned()).collect();
            assert!(files.len() <= 1, "{files:?}");
            files.concat()
        };
        let avd = s.env.load("watch").expect("load");
        let plan = |avd: &Avd, opts: &Opts| BootPlan::new(avd, opts, None);
        let mut watch = plan(&avd, &Opts::default());
        assert_eq!(props(&watch), LINES);
        assert!(watch.to_string().contains("\nadb       USB properties set"), "{watch}");
        watch.stretch_timeouts(10, "");
        assert_eq!(props(&watch), format!("{LINES}ro.hw_timeout_multiplier=10\n"));

        assert_eq!(props(&plan(&s.env.load("phone").expect("load"), &Opts::default())), "", "a phone's framework has adb on");
        assert_eq!(props(&plan(&avd, &Opts { unmodified_image: true, ..Opts::default() })), "");
        assert!(plan(&avd, &Opts { debug_boot: true, ..Opts::default() }).watch_adb.is_none());

        std::fs::write(dir("android-wear-signed").join("ramdisk.img"), b"\x1f\x8b gzip").expect("ramdisk");
        let unread = plan(&avd, &Opts::default());
        assert!(matches!(&unread.watch_adb, Some(Err(why)) if why.contains("LZ4")), "{unread}");
        assert!(unread.initrd().is_ok(), "the boot goes on");
        for other in ["ro.build.type=user\nro.build.version.sdk=37\n", "ro.build.type=userdebug\nro.build.version.sdk=36\n"] {
            std::fs::write(dir("android-wear-signed").join("build.prop"), other).expect("props");
            assert!(plan(&s.env.load("watch").expect("load"), &Opts::default()).watch_adb.is_none(), "{other}");
        }
    }

    /// An image whose vendor partition sets the property itself, which init reads after the ramdisk's (#5297).
    #[test]
    fn longer_timeouts_turn_off_the_images_own_line() {
        let s = sdk("own-timeouts");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        std::fs::write(dir.join("ramdisk.img"), emu_avd::testing::ramdisk("", "")).expect("ramdisk");
        let props = "ro.a=1\nro.hw_timeout_multiplier=3\n";
        let img = emu_avd::testing::system_img_props(&dir, props, "ro.product.b=1\n");
        let line = std::fs::read(&img).expect("image").windows(props.len()).position(|w| w == props.as_bytes()).expect("the file") + 7;
        let avd = s.env.load("x86").expect("load");
        let stretched = |avd: &Avd, opts: &Opts, times, board: Option<X86Board>| {
            let mut p = BootPlan::new(avd, opts, None);
            p.x86_board = board.or(p.x86_board);
            p.stretch_timeouts(times, "");
            let patch = p.disks.iter().find(|d| d.serial == "system").expect("system").patch.clone();
            (p.to_string(), patch.map(|w| w.to_vec()), p.initrd().expect("initrd").len())
        };
        let turned_off = Some(vec![(line as u64, b"#".to_vec())]);
        let (plan, patch, plain) = stretched(&avd, &Opts::default(), 1, None);
        assert!(patch.is_none() && !plan.contains("\ntimeouts"), "{plan}");
        for board in [X86Board::Native, X86Board::Soft] {
            let (plan, patch, initrd) = stretched(&avd, &Opts::default(), 10, Some(board));
            assert_eq!(patch, turned_off, "{plan}");
            assert!(initrd > plain, "with the ramdisk's archive");
            assert!(plan.contains("stretched 10 times (+ ramdisk archive; turned off in memory: /vendor/build.prop's 3)"), "{plan}");
        }
        let as_shipped = Opts { unmodified_image: true, ..Opts::default() };
        let (plan, patch, _) = stretched(&avd, &as_shipped, 10, None);
        assert!(patch.is_none() && !plan.contains("\ntimeouts"), "{plan}");

        // What the guest writes to its own copy of the disk stays there, and the board reads over it.
        let writable = Opts { writable_system: true, ..Opts::default() };
        let (plan, patch, _) = stretched(&avd, &writable, 10, Some(X86Board::Native));
        assert_eq!(patch, turned_off, "{plan}");

        // The ramdisk can't get the number: the image keeps its own.
        std::fs::write(dir.join("ramdisk.img"), b"\x1f\x8b gzip").expect("ramdisk");
        let (plan, patch, _) = stretched(&avd, &Opts::default(), 10, None);
        assert!(patch.is_none() && plan.contains("timeouts  Android's stay as the image has them"), "{plan}");
    }

    /// Only a boot that asks for it, which is simee's own CPU's, starts the Java heap larger: one archive with the timeouts' line.
    #[test]
    fn a_larger_java_heap_goes_in_beside_the_longer_timeouts() {
        let s = sdk("java-heap");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        let ramdisk = emu_avd::testing::ramdisk("", "");
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        let vendor = "ro.hw_timeout_multiplier=3\ndalvik.vm.heapstartsize=8m\n";
        emu_avd::testing::system_img_props(&dir, vendor, "ro.product.b=1\n");
        let avd = s.env.load("x86").expect("load");
        let writes = |p: &BootPlan| p.disks.iter().find(|d| d.serial == "system").expect("system").patch.clone().map_or(0, |w| w.len());
        let plan = |times, var: Option<&str>| {
            let mut p = BootPlan::new(&avd, &Opts::default(), None);
            p.stretch_timeouts(times, "");
            if let Some(var) = var {
                p.larger_heap(Some(var)).expect("a good value");
            }
            p
        };
        // What the initrd has after the image's ramdisk, unpacked far enough to read the property file.
        let props = |p: &BootPlan| {
            let initrd = p.initrd().expect("initrd");
            let added = &initrd[ramdisk.len()..];
            let cpio = emu_avd::debug_boot::unlz4_legacy(added).unwrap_or_default();
            String::from_utf8_lossy(&cpio).into_owned()
        };
        // Never asked (a guest on any other CPU), and `stock`: nothing of the heap.
        for (var, said) in [(None, false), (Some("stock"), true)] {
            let p = plan(1, var);
            assert_eq!((writes(&p), p.to_string().contains("\njava heap the image's own")), (0, said), "{p}");
        }
        let stretched = plan(10, Some("stock"));
        assert_eq!(writes(&stretched), 1);
        for (times, lines, turned_off) in [(10, true, 2), (1, false, 1)] {
            let p = plan(times, Some("large"));
            let said = p.to_string();
            assert!(said.contains("java heap dalvik.vm.heapstartsize=32m, dalvik.vm.heapminfree=8m, dalvik.vm.heapmaxfree=32m"), "{said}");
            assert!(said.contains("the image's were dalvik.vm.heapstartsize=8m"), "{said}");
            assert_eq!(writes(&p), turned_off, "{said}");
            let initrd = p.initrd().expect("initrd");
            let heap = emu_avd::ramdisk_props::archive(
                &ramdisk,
                &(emu_avd::java_heap::lines() + if lines { "ro.hw_timeout_multiplier=10\n" } else { "" }),
            )
            .expect("archive");
            assert!(initrd.windows(heap.len()).any(|w| w == heap), "one archive with every line: {}", props(&p));
        }
        let mut shipped = BootPlan::new(&avd, &Opts { unmodified_image: true, ..Opts::default() }, None);
        shipped.larger_heap(None).expect("unset");
        assert!(shipped.java_heap.is_none() && writes(&shipped) == 0);
        assert!(BootPlan::new(&avd, &Opts::default(), None).larger_heap(Some("big")).is_err());
    }

    /// Everything that emu changes by itself is there in the first plan and gone from the second, with the flag or the AVD's setting.
    #[test]
    fn an_unmodified_image_boots_with_nothing_of_it_changed() {
        const GPU: &[u8] = b"\x7fELF vermagic=6.12.81-android17-0 SMP preempt mod_unload\0";
        let s = sdk("unmodified");
        let dir = s.root.join("sdk/system-images/android-36/default/x86_64");
        let own = emu_avd::testing::waiting_init();
        let ramdisk = emu_avd::debug_boot::lz4_legacy(&sim_core::initramfs::archive(&[
            ("init", &own),
            ("lib/modules/modules.load", b"virtio_mmio.ko\n"),
            ("lib/modules/modules.dep", b"/lib/modules/virtio_mmio.ko:\n"),
        ]));
        std::fs::write(dir.join("ramdisk.img"), &ramdisk).expect("ramdisk");
        emu_avd::testing::system_img_dlkm(&dir, &[("virtio-gpu.ko", GPU), ("modules.dep", b"virtio-gpu.ko:\n")]);
        let mut avd = s.env.load("x86").expect("load");
        let added = |p: &BootPlan| p.initrd().expect("initrd").len() - ramdisk.len() - p.bootconfig.encode().len();

        let fast = BootPlan::new(&avd, &Opts::default(), None);
        assert!(fast.unmodified.is_none() && fast.init.is_some() && matches!(fast.gpu_driver, Some(Ok(_))), "{fast}");
        assert!(added(&fast) > 0);

        let as_shipped = |p: &BootPlan, by: &str| {
            assert_eq!(p.unmodified.as_deref(), Some(by));
            assert!(
                p.init.is_none() && p.gpu_driver.is_none() && p.input_driver.is_none() && p.vendor_fix.is_none() && p.system_ca.is_none(),
                "{p}"
            );
            assert!(p.disks.iter().all(|d| d.patch.is_none()), "{p}");
            assert!(p.initrd().expect("initrd").starts_with(&ramdisk));
            assert_eq!(added(p), 0, "the ramdisk and the bootconfig, no more");
            assert!(p.to_string().contains("image     as shipped"), "{p}");
        };
        let flag = Opts { unmodified_image: true, ..Opts::default() };
        as_shipped(&BootPlan::new(&avd, &flag, None), "-unmodified-image");
        std::sync::Arc::make_mut(&mut avd.config).insert("simee.image".into(), "unmodified".into());
        as_shipped(&BootPlan::new(&avd, &Opts::default(), None), "simee.image=unmodified");
    }

    #[test]
    fn a_guest_may_sleep_only_when_asked_and_where_it_can() {
        let s = sdk("allow-suspend");
        let mut avd = s.env.load("phone").expect("load");
        let property = |avd: &Avd, opts: &Opts| {
            let plan = BootPlan::new(avd, opts, None);
            assert_eq!(plan.may_suspend, plan.bootconfig.get(emu_avd::suspend::BOOT_PROPERTY) == Some("1"));
            plan.may_suspend
        };
        let flag = Opts { allow_suspend: true, ..Opts::default() };
        let can = cfg!(target_os = "macos") && !avd.is_x86_64();
        assert!(!property(&avd, &Opts::default()));
        assert_eq!(property(&avd, &flag), can);
        assert_eq!(may_suspend(&avd, &flag).is_ok(), can);
        std::sync::Arc::make_mut(&mut avd.config).insert("simee.suspend".into(), "allow".into());
        assert_eq!(property(&avd, &Opts::default()), can);
        let x86 = s.env.load("x86").expect("load");
        let can = cfg!(all(target_os = "linux", target_arch = "x86_64"));
        for (opts, sleeps) in [(&flag, can), (&Opts::default(), false)] {
            assert_eq!(property(&x86, opts), sleeps);
            assert_eq!(BootPlan::new(&x86, opts, None).cmdline.split(' ').any(|w| w == "no-kvmclock"), sleeps);
        }
    }

    #[test]
    fn an_unmodified_image_and_a_change_to_it_are_refused_together() {
        let s = sdk("unmodified-refused");
        let mut avd = s.env.load("phone").expect("load");
        let flag = || Opts { unmodified_image: true, ..Opts::default() };
        let why = |avd: &Avd, opts: Opts, var| unmodified_with(avd, &opts, var).expect_err("a contradiction").to_string();
        assert_eq!(unmodified_with(&avd, &Opts::default(), Some("10")).expect("not asked"), None);
        assert_eq!(unmodified_with(&avd, &flag(), Some("1")).expect("no change").as_deref(), Some("-unmodified-image"));
        assert!(why(&avd, flag(), Some("10")).contains("EMU_TIMEOUT_MULTIPLIER would change it"));
        assert!(why(&avd, Opts { balloon: true, ..flag() }, None).contains("-balloon would change it"));
        assert!(why(&avd, Opts { debug_boot: true, ..flag() }, None).contains("-debug-boot would change it"));
        assert!(why(&avd, Opts { allow_suspend: true, ..flag() }, None).contains("-allow-suspend"));
        std::sync::Arc::make_mut(&mut avd.config).insert("simee.image".into(), "shipped".into());
        assert!(why(&avd, Opts::default(), None).contains("expected unmodified or fast"));
        emu_avd::system_ca::declare(&avd.dir, ROOT).expect("declare");
        std::sync::Arc::make_mut(&mut avd.config).insert("simee.image".into(), "unmodified".into());
        assert!(why(&avd, Opts::default(), None).contains("a CA declared for this AVD"));
    }

    #[test]
    fn a_first_boot_that_authorizes_the_adb_key_is_a_debug_boot_without_the_flag() {
        let s = sdk("authorize-plan");
        let images = s.root.join("sdk/system-images/android-36");
        std::fs::write(images.join("google_apis/arm64-v8a/build.prop"), "ro.build.type=userdebug\nro.build.version.sdk=36\n")
            .expect("props");
        let rel = "system-images/android-36/google_apis_playstore/arm64-v8a";
        let play = s.root.join("sdk").join(rel);
        std::fs::create_dir_all(&play).expect("image dir");
        for f in ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img"] {
            std::fs::write(play.join(f), b"x").expect("image file");
        }
        std::fs::write(play.join("build.prop"), "ro.build.type=user\nro.build.version.sdk=36\n").expect("props");
        s.env.create_avd(&NewAvd::for_image("play", rel)).expect("create");
        let avd = s.env.load("play").expect("load");
        // `Instance::plan` asks for the debug boot while the key is pending, with no -debug-boot.
        let debug = BootPlan::with_debug_boot(&avd, &Opts::default(), None, true);
        assert!(matches!(debug.debug_boot, Some(Ok(_))), "{debug}");
        assert_eq!(debug.bootconfig.get("androidboot.verifiedbootstate"), Some("orange"));
        // The boot after it, once the key is in: the plain plan, the same as `new`'s.
        let normal = BootPlan::with_debug_boot(&avd, &Opts::default(), None, false);
        assert!(normal.debug_boot.is_none());
        assert_eq!(normal.to_string(), BootPlan::new(&avd, &Opts::default(), None).to_string());
    }

    #[test]
    fn logcat_files_rotate_at_their_cap() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("emu-logcat-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("logcat.txt");
        std::fs::write(&path, "old run\n").expect("old");
        let mut f = RotatingFile::create(&path, 10).expect("create");
        assert_eq!(std::fs::read(&path).expect("read"), b"", "a new process starts the file again");
        f.write_all(b"aaaa\n").and_then(|()| f.write_all(b"bbbb\n")).expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"aaaa\nbbbb\n");
        f.write_all(b"cccc\n").expect("write");
        assert_eq!(std::fs::read(dir.join("logcat.txt.1")).expect("rotated"), b"aaaa\nbbbb\n");
        assert_eq!(std::fs::read(&path).expect("read"), b"cccc\n");
        // A chunk bigger than the cap still goes in whole, into a fresh file.
        f.write_all(&[b'x'; 25]).expect("write");
        assert_eq!(std::fs::read(dir.join("logcat.txt.1")).expect("rotated"), b"cccc\n");
        assert_eq!(std::fs::read(&path).expect("read").len(), 25);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dry_run_says_how_far_androids_timeouts_are_stretched() {
        let s = sdk("dry-timeouts");
        std::fs::write(s.root.join("sdk/system-images/android-36/google_apis/arm64-v8a/ramdisk.img"), emu_avd::testing::ramdisk("", ""))
            .expect("ramdisk");
        let said = |var, software, accel| {
            let (times, when) = timeouts_of(var, software, accel).expect("a good value");
            let mut p = plan(&s, "phone");
            p.stretch_timeouts(times, when);
            p.to_string().lines().find(|l| l.starts_with("timeouts")).unwrap_or_default().to_string()
        };
        for software in [false, true] {
            assert!(said(Some("3"), software, None).contains("stretched 3 times (+ ramdisk archive"), "{software}");
            assert_eq!(said(Some("1"), software, None), "");
            assert!(timeouts_of(Some("0"), software, None).is_err(), "the boot refuses it too");
        }
        assert_eq!(said(None, false, None), "");
        assert!(said(None, true, Some(false)).contains("stretched 10 times (+"));
        assert!(said(None, true, None).contains("10 times if the guest's CPU is emulated"));
        assert_eq!(said(None, true, Some(true)), "", "KVM or no boot");
    }

    /// #6233: a guest on simee's own arm64 CPU is told what to leave out, by bootconfig; other CPUs aren't.
    #[test]
    fn a_boot_on_simees_arm_cpu_leaves_out_its_trims() {
        let s = sdk("soft-trims");
        let bc = |p: &BootPlan, k: &str| p.bootconfig.entries().iter().find(|(name, _)| name == k).map(|(_, v)| v.clone());
        let key = "androidboot.debug.sf.nobootanimation";

        let untouched = plan(&s, "phone");
        assert_eq!((bc(&untouched, key), untouched.trims.len()), (None, 0), "only the arm interpreter trims");

        let mut p = plan(&s, "phone");
        p.trim_boot(None).expect("default");
        assert_eq!(bc(&p, key).as_deref(), Some("1"));
        assert_eq!(p.trims, emu_avd::soft_trim::DEFAULT);

        let mut none = plan(&s, "phone");
        none.trim_boot(Some("none")).expect("none");
        assert_eq!((bc(&none, key), none.trims.len()), (None, 0));

        assert!(plan(&s, "phone").trim_boot(Some("everything")).expect_err("no such trim").contains("EMU_ARM_TRIMS"));

        // An image that boots as shipped keeps its own.
        let mut shipped = plan(&s, "phone");
        shipped.unmodified = Some("test".into());
        shipped.trim_boot(None).expect("accepted");
        assert_eq!((bc(&shipped, key), shipped.trims.len()), (None, 0));
    }

    /// A guest reset builds a new machine config; what the boot before it logged (a panic's
    /// text) stays in console.log and the logcat file.
    #[cfg(hv)]
    #[test]
    fn a_reset_keeps_the_logs_of_the_boot_before() {
        let s = sdk("reset-logs");
        let avd = s.env.load("phone").expect("load");
        let logcat = s.root.join("logcat.txt");
        // A port outside 5554..5682, so no real emulator or farm is affected by its claim.
        let opts = Opts { port: Some(6990), gpu: Some("off".into()), logcat_output: Some(logcat.display().to_string()), ..Opts::default() };
        let inst = Instance::prepare(&avd, &opts).expect("prepare");
        let launched = std::time::Instant::now();
        let mut first = inst.machine_config(&opts, launched).expect("config");
        first.console.write_all(b"Kernel panic - not syncing: sysrq triggered crash\n").expect("console");
        first.logcat.as_ref().expect("logcat").send(b"F/libc: Fatal signal 6\n");
        drop(first);
        let mut second = inst.machine_config(&opts, launched).expect("config after reset");
        second.console.write_all(b"Booting Linux\n").expect("console");
        second.logcat.as_ref().expect("logcat").send(b"I/init: second boot\n");
        let console = std::fs::read_to_string(emu_avd::state_dir(&avd.dir).join("console.log")).expect("console.log");
        assert_eq!(console, "Kernel panic - not syncing: sysrq triggered crash\nBooting Linux\n");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(&logcat).unwrap_or_default() != "F/libc: Fatal signal 6\nI/init: second boot\n" {
            assert!(std::time::Instant::now() < deadline, "{:?}", std::fs::read_to_string(&logcat));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop((second, inst));
        if let Some(locks) = emu_avd::port_lock_dir() {
            let _ = std::fs::remove_file(locks.join("6990.lock"));
        }
    }

    /// Runs `body` as test `name` of this module in a process of its own: this binary again,
    /// with only that test. A claim's lock is shared with every child spawned while it is open
    /// (spawning copies the file table before the exec closes it), so in the harness, where
    /// other tests spawn children at any moment, a dropped claim can stay held for as long as
    /// such a child takes to exec. Alone, a test sees a dropped claim freed at once.
    fn in_own_process(name: &str, body: impl FnOnce()) {
        const ALONE: &str = "SIMEE_EMU_TEST_ALONE";
        if std::env::var_os(ALONE).is_some_and(|v| v == name) {
            return body();
        }
        let module = module_path!().split_once("::").map_or(module_path!(), |(_, m)| m);
        let exe = std::env::current_exe().expect("test binary");
        let out = std::process::Command::new(exe)
            .args(["--exact", &format!("{module}::{name}"), "--nocapture", "--test-threads=1"])
            .env(ALONE, name)
            .output()
            .expect("running the test alone");
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "{name} alone: {}\n{text}", out.status);
    }

    #[test]
    fn parallel_launches_claim_distinct_ports() {
        in_own_process("parallel_launches_claim_distinct_ports", parallel_launches_claim_distinct_ports_alone);
    }

    fn parallel_launches_claim_distinct_ports_alone() {
        let dir = std::env::temp_dir().join(format!("emu-ports-{}", std::process::id()));
        // Sixteen launches at once, every pair probing free: each gets its own pair.
        let picked: Vec<(u16, std::fs::File)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16).map(|_| s.spawn(|| pick_port(&dir, 5600..=5682, |_| true).expect("a port"))).collect();
            handles.into_iter().map(|h| h.join().expect("thread")).collect()
        });
        let mut ports: Vec<u16> = picked.iter().map(|(p, _)| *p).collect();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), 16, "{ports:?}");
        assert!(ports.iter().all(|p| p % 2 == 0 && (5600..=5630).contains(p)), "{ports:?}");
        // A held claim is skipped and an explicit claim of it refused; a pair in use (a stock
        // emulator's) is skipped too. Dropping a claim frees its port.
        assert!(claim_port(&dir, 5600).is_none());
        assert_eq!(pick_port(&dir, 5600..=5682, |p| p != 5633).map(|(p, _)| p), Some(5634));
        drop(picked);
        assert_eq!(pick_port(&dir, 5600..=5682, |_| true).map(|(p, _)| p), Some(5600));
        assert!(pick_port(&dir, 5600..=5602, |_| false).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_configured_range_picks_its_lowest_free_pair_and_a_full_one_refuses() {
        in_own_process("a_configured_range_picks_its_lowest_free_pair_and_a_full_one_refuses", a_configured_range_alone);
    }

    fn a_configured_range_alone() {
        let dir = std::env::temp_dir().join(format!("emu-range-{}", std::process::id()));
        let range = emu_avd::parse_ports("5700-5704").expect("range");
        // A fake probe: the pair at 5700 is in use, so the lowest free even port is 5702.
        let a = pick_port(&dir, range.clone(), |p| !(5700..=5701).contains(&p)).expect("a port");
        assert_eq!(a.0, 5702);
        let b = pick_port(&dir, range.clone(), |p| !(5700..=5701).contains(&p)).expect("a port");
        assert_eq!(b.0, 5704, "5702 is claimed now");
        assert!(pick_port(&dir, range.clone(), |p| !(5700..=5701).contains(&p)).is_none(), "the range is full");
        drop((a, b));
        assert_eq!(pick_port(&dir, range, |_| true).map(|(p, _)| p), Some(5700));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_form_factor_gets_its_devices() {
        let s = sdk("devices");
        let shape = |p: &BootPlan| (p.touch_screen, p.touchpad, p.dual_mode_mouse, p.xr, p.car, p.sound);
        assert_eq!(shape(&plan(&s, "phone")), (true, None, false, false, false, true), "the image enables VirtioSndCard");
        assert_eq!(shape(&plan(&s, "watch")), (true, None, false, false, false, true));
        assert_eq!(shape(&plan(&s, "tv")), (false, None, false, false, false, true), "no touch screen");
        assert_eq!(shape(&plan(&s, "car")), (true, None, false, false, true, true), "the VHAL and a sound card");
        assert_eq!(shape(&plan(&s, "headset")), (true, None, true, true, false, true));
        assert_eq!(shape(&plan(&s, "glasses")), (true, Some((1542, 297)), false, true, false, true), "a touchpad, no mouse");

        let tv = plan(&s, "tv").devices().join(", ");
        assert!(tv.contains("virtio-input: keyboard (qwerty2), rotary") && !tv.contains("multi-touch"), "{tv}");
        let glasses = plan(&s, "glasses").devices().join(", ");
        assert!(glasses.contains("virtio-input: touchpad") && !glasses.contains("dual-mode mouse"), "{glasses}");
        assert!(plan(&s, "car").devices().contains(&"qemud:car (vehicle HAL)"));
        assert!(plan(&s, "headset").devices().contains(&"qemud:xr_service"));

        // Stock's bootconfig for the dual-mode mouse: the guest positions its cursor absolutely
        // only with the driver flag (#1137). Devices without the mouse don't get it.
        let mouse = |n: &str| {
            let p = plan(&s, n);
            ["androidboot.qemu.dual_mode_mouse_driver", "androidboot.qemu.dual_mode_mouse_hide_guest_cursor"]
                .map(|k| p.bootconfig.get(k).map(str::to_owned))
        };
        assert_eq!(mouse("headset"), [Some("1".to_owned()), Some("1".to_owned())]);
        assert_eq!(mouse("glasses"), [None, None], "a touchpad, no mouse");
        assert_eq!(mouse("phone"), [None, None]);
    }

    #[test]
    fn a_pixel_fold_gets_its_images_device_states_and_skin_overlays() {
        let s = sdk("fold");
        let rel = "system-images/android-36/google_apis/arm64-v8a";
        let image = s.root.join("sdk").join(rel);
        std::fs::write(image.join("advancedFeatures.ini"), "VirtioSndCard = on\nDeviceStateOnBoot = on\nDeviceSkinOverlay = on\n")
            .expect("features");
        let states = image.join("data/misc/pixel_fold/devicestate");
        std::fs::create_dir_all(&states).expect("mkdir");
        std::fs::write(states.join("device_state_configuration.xml"), "<device-state-config>\n  <device-state/>\n</device-state-config>\n")
            .expect("xml");
        let fold = sim_core::form_factor::Kind::new(sim_core::platform::Platform::Android, sim_core::form_factor::FormFactor::Foldable)
            .expect("fold")
            .profile();
        s.env.create_avd(&NewAvd::for_profile("pf", rel, &fold)).expect("create");
        let avd = s.env.load("pf").expect("load");
        let p = plan(&s, "pf");
        assert_eq!(p.bootconfig.get("androidboot.qemu.device_state"), Some("<device-state-config><device-state/></device-state-config>"));
        assert_eq!(
            crate::fold::skin_overlays(&avd),
            [
                "cmd overlay enable com.android.internal.emulation.pixel_fold",
                "cmd overlay enable com.android.systemui.emulation.pixel_fold"
            ]
        );
        // A phone on the same image gets neither.
        assert_eq!(plan(&s, "phone").bootconfig.get("androidboot.qemu.device_state"), None);
        assert!(crate::fold::skin_overlays(&s.env.load("phone").expect("load")).is_empty());
        // Nor does a foldable whose image doesn't ship its device.
        s.env
            .create_avd(&NewAvd::for_profile("duo", rel, &fold.clone().with_screen(2784, 1800, sim_core::form_factor::Density::Dpi(401))))
            .expect("duo");
        assert_eq!(plan(&s, "duo").bootconfig.get("androidboot.qemu.device_state"), None);
    }

    #[test]
    fn plans_tell_the_guest_its_screen_and_shape() {
        let s = sdk("boot");
        let watch = plan(&s, "watch");
        assert_eq!((watch.screen, watch.ram_bytes), ((454, 454, 320), 1 << 30), "512 MB, booted with stock's padding");
        let bc = |p: &BootPlan, k: &str| p.bootconfig.get(k).map(str::to_owned);
        assert_eq!(bc(&watch, "androidboot.emulator.circular").as_deref(), Some("1"));
        assert_eq!(bc(&watch, "androidboot.qemu.skin").as_deref(), Some("454x454"));
        assert_eq!(bc(&watch, "androidboot.qemu.avd_name").as_deref(), Some("watch"));
        assert_eq!(bc(&watch, "androidboot.vbmeta.size").as_deref(), Some("6592"));
        assert_eq!(bc(&watch, "androidboot.hardware.gltransport"), None, "no renderer, no graphics transport");
        assert!(watch.boot_props.contains(&("qemu.hw.mainkeys".into(), "1".into())));
        assert_eq!(bc(&plan(&s, "phone"), "androidboot.emulator.circular"), None);

        let with_gpu = BootPlan::new(&s.env.load("phone").expect("load"), &Opts::default(), Some(PathBuf::from("/r/lib64")));
        assert_eq!(bc(&with_gpu, "androidboot.hardware.gltransport").as_deref(), Some("virtio-gpu-asg"));
        assert!(with_gpu.devices().iter().any(|d| d.starts_with("virtio-gpu")));

        let glasses = plan(&s, "glasses");
        assert!(
            glasses.cmdline.starts_with(BASE_CMDLINE) && glasses.cmdline.ends_with(" 8250.nr_uarts=1"),
            "the image's cmdline is appended"
        );
        assert_eq!((glasses.screen, glasses.ram_bytes), ((450, 450, 160), 2 << 30));
        assert_eq!(plan(&s, "car").ram_bytes, 3686 << 20);
        assert_eq!(plan(&s, "car").kind, "Android Automotive · Auto");
    }

    /// Only phones, tablets and foldables follow their guest's rotation: an XR headset, display
    /// glasses, a TV, a car and a watch log nothing for it and get no watch on their log.
    #[test]
    fn only_displays_that_turn_follow_the_guests_rotation() {
        let s = sdk("turns");
        for name in ["watch", "tv", "car", "headset", "glasses"] {
            let avd = s.env.load(name).expect("load");
            assert!(!follows_rotation(&avd), "{name}");
            assert_eq!(BootPlan::new(&avd, &Opts::default(), None).bootconfig.get("androidboot.logcat"), Some("*:S"), "{name}");
            let mine = Opts { logcat: Some("MyApp:D *:S".into()), ..Opts::default() };
            assert_eq!(BootPlan::new(&avd, &mine, None).bootconfig.get("androidboot.logcat"), Some("MyApp:D *:S"), "{name}");
        }
        let phone = s.env.load("phone").expect("load");
        assert!(follows_rotation(&phone));
        let mine = Opts { logcat: Some("MyApp:D *:S".into()), ..Opts::default() };
        assert_eq!(
            BootPlan::new(&phone, &mine, None).bootconfig.get("androidboot.logcat"),
            Some("MyApp:D WindowManager:I ActivityTaskManager:I *:S")
        );
        // A foldable also tells emu when its window transitions end (#3056): WindowManager's
        // verbose lines, which a phone's filter leaves out.
        let fold = NewAvd {
            extra: sim_core::fold::pixel_fold().config(),
            ..NewAvd::for_image("fold", "system-images/android-36/google_apis/arm64-v8a")
        };
        s.env.create_avd(&fold).expect("create");
        assert_eq!(
            BootPlan::new(&s.env.load("fold").expect("load"), &mine, None).bootconfig.get("androidboot.logcat"),
            Some("MyApp:D ActivityTaskManager:I WindowManager:V *:S")
        );
        // Without a display to turn or output to write, there's no stream to keep.
        assert!(logcat_sink(&Opts::default(), None).expect("sink").is_none());
    }

    /// API 29 and 30 take their logcat filter through `qemu.cmdline`, at most `PROP_VALUE_MAX`
    /// bytes (a longer value isn't set, and logcat -Q logs nothing): emu adds nothing to it there
    /// and doesn't follow their rotation, so the property is main's, the default and a typical
    /// `-logcat` fit, and `rotation` says it doesn't know. API 31 and later read it from the log.
    #[test]
    fn images_whose_log_goes_through_qemu_cmdline_keep_the_users_filter() {
        let s = sdk("cmdline-rotation");
        add_image(&s, "q", 29, "");
        add_image(&s, "r", 30, "");
        add_image(&s, "s", 31, "AndroidbootProps2 = on\n");
        let prop = |name: &str, opts: &Opts| {
            let p = BootPlan::new(&s.env.load(name).expect("load"), opts, None);
            p.boot_props.iter().find(|(k, _)| k == "qemu.cmdline").map(|(_, v)| v.clone())
        };
        let typical = Opts { logcat: Some("ActivityManager:I *:S".into()), ..Opts::default() };
        let to_file = Opts { logcat_output: Some("/tmp/l".into()), ..Opts::default() };
        for name in ["q", "r"] {
            let avd = s.env.load(name).expect("load");
            assert!(sim_core::rotation::turns(avd.profile().kind.form_factor), "{name}: a phone");
            assert!(!follows_rotation(&avd) && rotation_unknown(&avd), "{name}");
            for (opts, filter) in [(&Opts::default(), "*:S"), (&typical, "ActivityManager:I,*:S"), (&to_file, "*:V")] {
                let line = prop(name, opts).expect("qemu.cmdline");
                assert!(line.len() <= PROP_VALUE_MAX, "{name}: {} bytes: {line}", line.len());
                assert_eq!(line, format!("androidboot.logcat={filter} androidboot.consolepipe=qemu_pipe,pipe:logcat"), "{name}");
            }
        }
        let s31 = s.env.load("s").expect("load");
        assert!(follows_rotation(&s31) && !rotation_unknown(&s31));
        assert_eq!(prop("s", &Opts::default()), None);
        assert_eq!(
            BootPlan::new(&s31, &typical, None).bootconfig.get("androidboot.logcat"),
            Some("ActivityManager:I WindowManager:I ActivityTaskManager:I *:S")
        );
        // A display that never turns is upright, not unknown.
        assert!(!rotation_unknown(&s.env.load("tv").expect("load")));
    }

    /// An exit writes out logcat's whole queue before `_exit` (#933): every line sent reaches
    /// `-logcat-output`'s file by the time `flush_output` returns.
    #[test]
    fn flushing_before_an_exit_writes_logcats_queued_tail() {
        let dir = std::env::temp_dir().join(format!("emu-logcat-drain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("logcat.txt");
        let opts = Opts { logcat_output: Some(path.display().to_string()), ..Opts::default() };
        let spool = logcat_sink(&opts, None).expect("sink").expect("a writer");
        let mut want = String::new();
        for i in 0..(LOGCAT_SPOOL_DEPTH / 2) {
            let line = format!("11-26 09:58:57.210   642   680 I Tag: line {i}\n");
            spool.send(line.as_bytes());
            want.push_str(&line);
        }
        // No time at all: the drain writes a file's queue itself, after at most the chunk the
        // writer thread is in, so a writer thread at utility priority that gets no turn on a
        // loaded host, or is preempted mid-burst, doesn't lose the tail (#1592, #1674).
        flush_output_with(Some(&spool), false, std::time::Duration::ZERO, || {});
        assert_eq!(spool.dropped(), 0);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), want);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An exit's drain writes logcat's queue itself only to a regular file (#1592): to stdout or a
    /// FIFO, which may be a pipe nobody reads, it would be stuck in the write.
    #[test]
    fn only_a_regular_file_drains_logcat_inline() {
        let dir = std::env::temp_dir().join(format!("emu-logcat-inline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("logcat.txt");
        let to = |logcat_output: Option<&Path>| {
            let opts =
                Opts { logcat_output: logcat_output.map(|p| p.display().to_string()), logcat: Some("*:V".into()), ..Opts::default() };
            logcat_sink(&opts, None).expect("sink").expect("a writer").drains_inline()
        };
        assert!(to(Some(&file)), "a regular file");
        assert!(!to(None), "stdout");
        #[cfg(unix)]
        {
            let fifo = dir.join("logcat.fifo");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo").success());
            use std::os::unix::fs::OpenOptionsExt as _;
            // Opening a FIFO to write waits for a reader.
            let reader = std::fs::File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&fifo).expect("reader");
            assert!(!to(Some(&fifo)), "a FIFO");
            drop(reader);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A forced exit never touches stdout (#933): logcat's writer may hold its lock, stuck in a
    /// write to a pipe nobody reads, on a chunk the drain didn't count. An orderly one flushes it.
    #[test]
    fn a_forced_flush_never_asks_for_stdout() {
        let mut asked = Vec::new();
        for forced in [true, false] {
            let mut flushed = false;
            flush_output_with(None, forced, LOGCAT_DRAIN_LIMIT, || flushed = true);
            asked.push(flushed);
        }
        assert_eq!(asked, [false, true], "forced, then orderly");
    }

    /// The rotation watch reads the guest's log as it's sent, not behind the spool's queue (whose
    /// writer thread runs at utility priority and drops chunks when it falls behind): the turn
    /// has happened by the time `send` returns.
    #[test]
    fn the_rotation_watch_reads_each_line_as_it_is_sent() {
        use sim_core::rotation::Rotation;
        let display = std::sync::Arc::new(emu_vmm::display::FrameStore::default());
        let spool = logcat_sink(&Opts::default(), Some(display.clone())).expect("sink").expect("a stream to watch");
        for (line, want) in [
            ("11-26 09:58:57.210   642   680 I WindowManager: Display id=0 rotation changed to 1 from 0\n", Rotation::Deg270),
            ("11-26 09:58:58.210   642   680 I WindowManager: Display id=0 rotation changed to 0 from 1\n", Rotation::Deg0),
            ("11-26 09:58:59.210   642   680 I WindowManager: Display id=0 rotation changed to 3 from 0\n", Rotation::Deg90),
        ] {
            spool.send(line.as_bytes());
            assert_eq!(display.rotation(), want, "{line}");
        }
        assert_eq!(spool.dropped(), 0);
    }

    /// The guest's log turns the display as each rotation line arrives (split across writes or
    /// not), and the user's output keeps only what their filter shows.
    #[test]
    fn the_guests_log_turns_the_display_and_the_user_sees_their_own_lines() {
        use sim_core::rotation::Rotation;
        use std::io::Write as _;
        #[derive(Clone, Default)]
        struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("out").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let display = std::sync::Arc::new(emu_vmm::display::FrameStore::default());
        let out = Shared::default();
        let user = sim_core::logcat::Filter::parse("MyApp:D *:S");
        let mut watch = rotation_watch(display.clone());
        let mut shown = UserLines { out: Box::new(out.clone()), filter: user, lines: Lines::default() };
        let mut send = |b: &[u8]| {
            watch(b);
            shown.write_all(b).expect("write");
        };
        let turn = "11-26 09:58:57.210   642   680 I WindowManager: Display id=0 rotation changed to 3 from 0, lastOrientation=-1\n";
        let (a, b) = turn.split_at(60);
        send(a.as_bytes());
        assert_eq!(display.rotation(), Rotation::Deg0, "half a line");
        send(format!("{b}11-26 09:58:57.300  4242  4242 D MyApp: hello\n11-26 09:58:57.301  4242  4242 V MyApp: quiet\n").as_bytes());
        assert_eq!(display.rotation(), Rotation::Deg90);
        assert_eq!(String::from_utf8_lossy(&out.0.lock().expect("out")), "11-26 09:58:57.300  4242  4242 D MyApp: hello\n");
        // API 34's line, back upright.
        send(
            b"11-26 10:07:09.487   540  1888 I ActivityTaskManager: Config changes=20000580 {winConfig={ mDisplayRotation=ROTATION_0 }}\n",
        );
        assert_eq!(display.rotation(), Rotation::Deg0);
        // An app that logs the same words under its own tag turns nothing.
        send(b"11-26 10:07:10.000  4242  4242 I MyApp: Display id=0 rotation changed to 1 from 0\n");
        assert_eq!(display.rotation(), Rotation::Deg0);
    }

    /// `-writable-system` (#3593): the system and vendor disks are the AVD's own copies, written in
    /// place, and the boot is unlocked as stock's is; without it, the SDK's images and no state.
    #[test]
    fn a_writable_system_boots_the_avds_own_copies_unlocked() {
        let s = sdk("writable");
        let avd = s.env.load("phone").expect("load");
        let dir = emu_avd::state_dir(&avd.dir);
        let image = |p: &BootPlan, serial: &str| {
            let d = p.disks.iter().find(|d| d.serial == serial).expect("disk");
            (d.path.clone(), d.mode)
        };
        let normal = BootPlan::new(&avd, &Opts::default(), None);
        assert_eq!(image(&normal, "system"), (avd.system_image(), DiskMode::Ephemeral));
        assert_eq!(image(&normal, "vendor"), (avd.vendor_image(), DiskMode::Ephemeral));
        assert_eq!(normal.bootconfig.get("androidboot.verifiedbootstate"), None);

        let writable = BootPlan::new(&avd, &Opts { writable_system: true, ..Opts::default() }, None);
        assert_eq!(image(&writable, "system"), (dir.join("system.img"), DiskMode::Persistent));
        assert_eq!(image(&writable, "vendor"), (dir.join("vendor.img"), DiskMode::Persistent));
        assert_eq!(writable.bootconfig.get("androidboot.verifiedbootstate"), Some("orange"));
        assert!(writable.missing().is_empty(), "the copies are made at boot");
        assert!(writable.to_string().contains(&format!(" {}\n", dir.join("system.img").display())), "{writable}");
        let (sys, ven) = (avd.system_image(), avd.vendor_image());
        assert_eq!(
            writable_images(&avd, &Opts::default()),
            [(sys.clone(), sys, dir.join("system.img")), (ven.clone(), ven, dir.join("vendor.img"))]
        );

        // -wipe-data starts the copies over, as stock does its overlays.
        for (_, _, copy) in writable_images(&avd, &Opts::default()) {
            assert!(WIPED.contains(&copy.file_name().and_then(|n| n.to_str()).expect("name")), "{}", copy.display());
        }

        // -read-only keeps even a writable system's writes in memory.
        let both = BootPlan::new(&avd, &Opts { writable_system: true, read_only: true, ..Opts::default() }, None);
        assert_eq!(image(&both, "system"), (dir.join("system.img"), DiskMode::Ephemeral));
    }

    /// A writable boot's system patches are read from the copy it boots, not the SDK's image
    /// (#3593): offsets from one land on the wrong bytes of the other once they differ.
    #[test]
    fn a_writable_boot_patches_from_the_copy_it_boots() {
        let s = sdk("writable-patch");
        let avd = s.env.load("phone").expect("load");
        emu_avd::system_ca::declare(&avd.dir, ROOT).expect("declare");
        let writable = Opts { writable_system: true, ..Opts::default() };
        let copy = emu_avd::state_dir(&avd.dir).join("system.img");
        let (img, _) = emu_avd::testing::system_img(&s.root, true);
        // The copy is a disk that takes the CA; the SDK's image (the test SDK's) is none.
        std::fs::copy(&img, &copy).expect("copy");
        let plan = BootPlan::new(&avd, &writable, None);
        let patch = plan.system_ca.clone().expect("declared").expect("patched from the copy");
        assert_eq!(plan.disks.iter().find(|d| d.serial == "system").and_then(|d| d.patch.clone()).as_deref(), Some(&patch.writes));
        assert!(matches!(BootPlan::new(&avd, &Opts::default(), None).system_ca, Some(Err(_))), "a normal boot reads the SDK's");
        // And the other way: the SDK's image takes it, the copy doesn't, so the writable boot goes without.
        std::fs::copy(&img, avd.system_image()).expect("image");
        std::fs::write(&copy, b"not a disk").expect("copy");
        assert!(matches!(BootPlan::new(&avd, &writable, None).system_ca, Some(Err(_))));
        assert!(matches!(BootPlan::new(&avd, &Opts::default(), None).system_ca, Some(Ok(_))));
    }

    #[cfg(boots)]
    /// The writable copy records its source; a source changed since (a new SDK revision) keeps the
    /// copy and warns, and a copy without a record adopts the current one.
    #[test]
    fn a_writable_copy_notices_a_changed_source() {
        let dir = std::env::temp_dir().join(format!("emu-writable-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let (image, copy, record) = (dir.join("sdk.img"), dir.join("system.img"), dir.join("system.img.source"));
        std::fs::write(&image, b"revision 1").expect("image");
        assert_eq!(writable_copy(&image, &image, &copy, true).expect("first"), None);
        assert_eq!(std::fs::read(&copy).expect("copy"), b"revision 1");
        assert_eq!(std::fs::read_to_string(&record).expect("record"), source_stamp(&image).expect("stamp"));
        std::fs::write(&copy, b"guest wrote").expect("guest");
        assert_eq!(writable_copy(&image, &image, &copy, true).expect("again"), None, "same source");

        std::fs::write(&image, b"revision 22").expect("new revision");
        let warning = writable_copy(&image, &image, &copy, true).expect("changed").expect("warns");
        assert!(warning.contains("changed since") && warning.contains("-wipe-data"), "{warning}");
        assert_eq!(std::fs::read(&copy).expect("copy"), b"guest wrote", "the copy is kept");

        std::fs::remove_file(&record).expect("rm");
        assert_eq!(writable_copy(&image, &image, &copy, true).expect("adopt"), None);
        assert_eq!(std::fs::read_to_string(&record).expect("record"), source_stamp(&image).expect("stamp"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(boots)]
    /// -wipe-data removes user data, the writable copies and their records, and the partial copies a
    /// killed first writable boot left, and nothing else.
    #[test]
    fn wipe_data_removes_the_copies_and_their_leftovers() {
        let dir = std::env::temp_dir().join(format!("emu-wipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let gone = [".system.img.partial-41-0", ".vendor.img.partial-41-1", ".system.img.partial", "system.img.source"];
        let kept = ["console.log", "instance.lock", "system-ca"];
        for f in WIPED.iter().chain(&["userdata.img"]).chain(&gone).chain(&kept) {
            std::fs::write(dir.join(f), b"x").expect("file");
        }
        wipe(&dir, &[dir.join("userdata.img")]).expect("wipe");
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).expect("ls").map(|e| e.expect("e").file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, kept);
        wipe(&dir, &[dir.join("userdata.img")]).expect("idempotent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plans_follow_the_command_line_and_find_missing_files() {
        let s = sdk("opts");
        let avd = s.env.load("phone").expect("load");
        let opts = Opts { cores: Some(2), memory_mb: Some(1536), read_only: true, no_boot_anim: true, ..Opts::default() };
        let p = BootPlan::new(&avd, &opts, None);
        assert_eq!((p.cpus, p.ram_bytes), (2, 1536 << 20));
        assert!(p.disks.iter().all(|d| d.mode == DiskMode::Ephemeral), "-read-only keeps every write in memory");
        assert_eq!(p.bootconfig.get("androidboot.debug.sf.nobootanimation"), Some("1"));
        assert!(p.missing().is_empty(), "the AVD's own disks are made at boot");

        // The console is quiet unless -show-kernel; logcat's stream is silent unless asked for,
        // but for the lines that say the display rotated.
        let p = BootPlan::new(&avd, &Opts::default(), None);
        assert!(p.cmdline.contains(" loglevel=3") && p.cmdline.contains("console=ttyAMA0"), "{}", p.cmdline);
        assert_eq!(p.bootconfig.get("androidboot.logcat"), Some("WindowManager:I ActivityTaskManager:I *:S"));
        let shown = BootPlan::new(&avd, &Opts { show_kernel: true, logcat: Some("*:I".into()), ..Opts::default() }, None);
        assert!(!shown.cmdline.contains("loglevel="), "{}", shown.cmdline);
        assert_eq!(shown.bootconfig.get("androidboot.logcat"), Some("*:I"));
        let to_file = BootPlan::new(&avd, &Opts { logcat_output: Some("/tmp/l".into()), ..Opts::default() }, None);
        assert_eq!(to_file.bootconfig.get("androidboot.logcat"), Some("*:V"));

        let userdata = p.disks.iter().find(|d| d.serial == "userdata").expect("userdata");
        assert_eq!((userdata.slot, userdata.mode), (slots::USERDATA, DiskMode::Persistent));
        std::fs::remove_file(avd.vendor_image()).expect("rm");
        assert_eq!(p.missing(), [avd.vendor_image().as_path()]);

        let text = p.to_string();
        for line in [
            "avd       phone (Android · Phone)",
            "machine   4 vCPUs, 2048 MB RAM, 720x1280 @ 320 dpi",
            "  userdata  slot 29 ",
            "bootconfig\n  androidboot.hardware=ranchu\n",
        ] {
            assert!(text.contains(line), "{line:?} missing from\n{text}");
        }
    }

    /// `-kernel`, `-ramdisk`, `-system`, `-vendor` and `-data` (#3592) win over the AVD's image and
    /// its `simee/` user data, each in its stock slot; the images stay read-only, `-data` follows
    /// `-read-only`, and a missing image the flag names is reported.
    #[test]
    fn image_flags_replace_the_avds_images_in_their_slots() {
        let s = sdk("image-flags");
        let avd = s.env.load("phone").expect("load");
        let own = BootPlan::new(&avd, &Opts::default(), None);
        let mine = s.root.join("mine");
        std::fs::create_dir_all(&mine).expect("dir");
        let at = |f: &str| mine.join(f);
        for f in ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img"] {
            std::fs::copy(avd.sysdir.join(f), at(f)).expect("copy");
        }
        let images = crate::args::Images {
            kernel: Some(at("kernel-ranchu")),
            ramdisk: Some(at("ramdisk.img")),
            system: Some(at("system.img")),
            vendor: Some(at("vendor.img")),
            data: Some(at("userdata.img")),
            cache: Some(at("cache.img")),
            encryption_key: Some(at("key.img")),
            ..Default::default()
        };
        let p = BootPlan::new(&avd, &Opts { images: images.clone(), ..Opts::default() }, None);
        assert_eq!((p.kernel.clone(), p.ramdisk.clone()), (at("kernel-ranchu"), at("ramdisk.img")));
        let disk = |p: &BootPlan, serial: &str| {
            p.disks.iter().find(|d| d.serial == serial).map(|d| (d.slot, d.path.clone(), d.mode)).expect("disk")
        };
        assert_eq!(disk(&p, "system"), (slots::SYSTEM, at("system.img"), DiskMode::Ephemeral));
        assert_eq!(disk(&p, "vendor"), (slots::VENDOR, at("vendor.img"), DiskMode::Ephemeral));
        assert_eq!(disk(&p, "userdata"), (slots::USERDATA, at("userdata.img"), DiskMode::Persistent));
        assert_eq!(disk(&p, "cache"), (slots::CACHE, at("cache.img"), DiskMode::Persistent));
        assert_eq!(disk(&p, "metadata"), (slots::METADATA, at("key.img"), DiskMode::Persistent));
        assert!(p.missing().is_empty(), "{:?}", p.missing());
        let ro = BootPlan::new(&avd, &Opts { images: images.clone(), read_only: true, ..Opts::default() }, None);
        assert_eq!(disk(&ro, "userdata").2, DiskMode::Ephemeral);
        // A flag only replaces its own file.
        let only = crate::args::Images { kernel: Some(at("kernel-ranchu")), ..Default::default() };
        let k = BootPlan::new(&avd, &Opts { images: only, ..Opts::default() }, None);
        assert_eq!((k.kernel.clone(), k.ramdisk.clone()), (at("kernel-ranchu"), avd.ramdisk()));
        assert_eq!(
            k.disks.iter().map(|d| d.path.clone()).collect::<Vec<_>>(),
            own.disks.iter().map(|d| d.path.clone()).collect::<Vec<_>>()
        );
        std::fs::remove_file(at("system.img")).expect("rm");
        std::fs::remove_file(at("kernel-ranchu")).expect("rm");
        assert_eq!(p.missing(), [at("kernel-ranchu").as_path(), at("system.img").as_path()]);
        assert!(p.to_string().contains(&at("vendor.img").display().to_string()), "{p}");
    }

    /// `-writable-system` with `-system` and `-vendor` (#3592): the AVD's copies start from those
    /// files, and a `-read-only` boot whose copy came from another image boots the image itself.
    #[test]
    fn a_writable_system_copies_the_image_flags_files() {
        let s = sdk("writable-image-flags");
        let avd = s.env.load("phone").expect("load");
        let dir = emu_avd::state_dir(&avd.dir);
        let mine = s.root.join("mine");
        std::fs::create_dir_all(&mine).expect("dir");
        for f in ["system.img", "vendor.img"] {
            std::fs::copy(avd.sysdir.join(f), mine.join(f)).expect("copy");
        }
        let images =
            crate::args::Images { system: Some(mine.join("system.img")), vendor: Some(mine.join("vendor.img")), ..Default::default() };
        let opts = Opts { images: images.clone(), writable_system: true, ..Opts::default() };
        assert_eq!(
            writable_images(&avd, &opts),
            [
                (mine.join("system.img"), avd.system_image(), dir.join("system.img")),
                (mine.join("vendor.img"), avd.vendor_image(), dir.join("vendor.img")),
            ]
        );
        let disk =
            |p: &BootPlan, serial: &str| p.disks.iter().find(|d| d.serial == serial).map(|d| (d.path.clone(), d.mode)).expect("disk");
        let p = BootPlan::new(&avd, &opts, None);
        assert_eq!(disk(&p, "system"), (dir.join("system.img"), DiskMode::Persistent));
        assert_eq!(disk(&p, "vendor"), (dir.join("vendor.img"), DiskMode::Persistent));
        // A copy recorded from the AVD's image: -read-only boots -system's file, not the copy.
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::copy(avd.system_image(), dir.join("system.img")).expect("copy");
        std::fs::write(dir.join("system.img.source"), b"size 1 mtime 0.000000000\n").expect("legacy record");
        assert!(copied_from(&dir.join("system.img"), &avd.system_image(), &avd.system_image()), "a legacy record is the AVD's");
        assert!(!copied_from(&dir.join("system.img"), &mine.join("system.img"), &avd.system_image()));
        let ro = BootPlan::new(&avd, &Opts { images, writable_system: true, read_only: true, ..Opts::default() }, None);
        assert_eq!(disk(&ro, "system"), (mine.join("system.img"), DiskMode::Ephemeral));
        assert_eq!(disk(&ro, "vendor"), (dir.join("vendor.img"), DiskMode::Ephemeral), "no vendor copy yet: made at boot");
    }

    #[cfg(boots)]
    /// A writable copy of another image (`-system` names a different file, #3592) is copied again,
    /// with a warning; a `-read-only` boot leaves the copy alone.
    #[test]
    fn a_writable_copy_of_another_image_is_copied_again() {
        let dir = std::env::temp_dir().join(format!("emu-writable-recopy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let (own, mine, copy) = (dir.join("sdk.img"), dir.join("mine.img"), dir.join("system.img"));
        std::fs::write(&own, b"sdk").expect("own");
        std::fs::write(&mine, b"mine").expect("mine");
        assert_eq!(writable_copy(&own, &own, &copy, true).expect("first"), None);
        std::fs::write(&copy, b"guest wrote").expect("guest");
        let warning = writable_copy(&mine, &own, &copy, false).expect("read-only").expect("warns");
        assert!(warning.contains("-read-only"), "{warning}");
        assert_eq!(std::fs::read(&copy).expect("copy"), b"guest wrote", "-read-only leaves it");
        let warning = writable_copy(&mine, &own, &copy, true).expect("recopy").expect("warns");
        assert!(warning.contains("copied it again"), "{warning}");
        assert_eq!(std::fs::read(&copy).expect("copy"), b"mine");
        assert!(copied_from(&copy, &mine, &own) && !copied_from(&copy, &own, &own));
        assert_eq!(writable_copy(&mine, &own, &copy, true).expect("again"), None, "same source");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The SD card is a sixth disk in a slot of its own, so the others keep theirs, and only for an
    /// AVD with `hw.sdCard=yes`, as stock.
    #[test]
    fn sdcard_attaches_a_sixth_disk_where_the_avd_has_a_card_slot() {
        let s = sdk("sdcard-flag");
        let mut avd = s.env.load("phone").expect("load");
        let with = |read_only| Opts {
            images: crate::args::Images { sdcard: Some("/s.img".into()), ..Default::default() },
            read_only,
            ..Opts::default()
        };
        let disks = |avd: &Avd, o: &Opts| {
            BootPlan::new(avd, o, None).disks.iter().map(|d| (d.slot, d.serial.clone(), d.path.clone(), d.mode)).collect::<Vec<_>>()
        };
        let mut set = |v: &str| {
            std::sync::Arc::make_mut(&mut avd.config).insert("hw.sdCard".into(), v.into());
            avd.clone()
        };
        let (off, on) = (set("no"), set("yes"));
        let plain = disks(&off, &Opts::default());
        assert_eq!(disks(&off, &with(false)), plain, "no card slot: ignored");
        assert_eq!(disks(&on, &Opts::default()), plain, "no -sdcard: no card");
        let card = disks(&on, &with(false));
        assert_eq!(card[..5], plain[..]);
        assert_eq!(card[5..], [(slots::SDCARD, "sdcard".to_string(), PathBuf::from("/s.img"), DiskMode::Persistent)]);
        assert_eq!(disks(&on, &with(true))[5].3, DiskMode::Ephemeral);
    }

    /// `-cache` elsewhere doesn't move the AVD's state directory with it.
    #[test]
    fn a_named_cache_keeps_the_avds_state_directory() {
        let s = sdk("cache-flag");
        let avd = s.env.load("phone").expect("load");
        let images = crate::args::Images { cache: Some("/elsewhere/c.img".into()), ..Default::default() };
        let p = BootPlan::new(&avd, &Opts { images, ..Opts::default() }, None);
        assert_eq!(p.state_dir, emu_avd::state_dir(&avd.dir));
    }

    #[test]
    fn a_disk_already_there_keeps_its_size_and_says_so() {
        assert_eq!(kept_size("partition-size", None, 6 << 30), None);
        assert_eq!(kept_size("partition-size", Some(6 << 30), 6 << 30), None);
        let n = kept_size("partition-size", Some(4 << 30), 6 << 30).expect("kept");
        assert!(n.contains("-partition-size 4096") && n.contains("6144 MB"), "{n}");
    }

    /// `-data` never names stock's files (#3592): anything inside the SDK, stock's files in the
    /// AVD's directory, a file under a stock qcow2 overlay, nor a symlink to one; the error names
    /// the path and why. A file of the user's (or in `simee/`) is taken, symlinks resolved.
    #[test]
    fn data_refuses_stock_files_and_resolves_symlinks() {
        let s = sdk("data-guard");
        let avd = s.env.load("phone").expect("load");
        let err = |p: &Path| format!("{:#}", checked_disk(&avd, "data", p).expect_err("refused"));
        let sdk_img = avd.sysdir.join("userdata.img");
        std::fs::write(&sdk_img, b"x").expect("sdk userdata");
        let e = err(&sdk_img);
        assert!(e.contains(&sdk_img.display().to_string()) && e.contains("inside the Android SDK"), "{e}");
        // A file still to be created inside the SDK is refused too.
        assert!(err(&avd.sysdir.join("new.img")).contains("inside the Android SDK"));
        let stock = avd.dir.join("userdata-qemu.img");
        std::fs::write(&stock, b"x").expect("stock userdata");
        let e = err(&stock);
        assert!(e.contains("userdata-qemu.img") && e.contains("stock emulator's file in AVD 'phone'"), "{e}");
        assert!(err(&avd.dir.join("cache.img.qcow2")).contains("stock emulator's file"));
        let mine = s.root.join("mine");
        std::fs::create_dir_all(&mine).expect("dir");
        let based = mine.join("base.img");
        std::fs::write(&based, b"x").expect("base");
        std::fs::write(mine.join("base.img.qcow2"), b"x").expect("overlay");
        assert!(err(&based).contains("base.img.qcow2"), "{}", err(&based));
        // simee's own state directory, and a file of the user's, are fine.
        let own = emu_avd::state_dir(&avd.dir).join("userdata.img");
        std::fs::create_dir_all(own.parent().expect("parent")).expect("simee dir");
        checked_disk(&avd, "data", &own).expect("simee's own");
        let fresh = mine.join("fresh.img");
        assert_eq!(checked_disk(&avd, "data", &fresh).expect("new file"), std::fs::canonicalize(&mine).expect("canon").join("fresh.img"));
        assert!(checked_disk(&avd, "data", &s.root.join("no-dir/x.img")).is_err(), "a missing directory");
        #[cfg(unix)]
        {
            let link = mine.join("link.img");
            std::os::unix::fs::symlink(&sdk_img, &link).expect("symlink");
            let e = err(&link);
            assert!(e.contains("link.img") && e.contains("inside the Android SDK"), "{e}");
            let dir_link = mine.join("avd-dir");
            std::os::unix::fs::symlink(&avd.dir, &dir_link).expect("dir symlink");
            assert!(err(&dir_link.join("userdata-qemu.img")).contains("stock emulator's file"));
        }
    }

    /// One writer per `-data` file (#3592): a second lock on the same resolved file is refused
    /// and names it; another file's lock is separate, and a dropped lock frees the file.
    #[test]
    fn data_lock_admits_one_writer() {
        let dir = std::env::temp_dir().join(format!("emu-data-lock-{}", std::process::id()));
        let (a, b) = (Path::new("/data/a.img"), Path::new("/data/b.img"));
        let held = lock_disk(&dir, "data", a).expect("first");
        let e = format!("{:#}", lock_disk(&dir, "data", a).expect_err("second writer"));
        assert!(e.contains("a.img") && e.contains("another emulator instance"), "{e}");
        let other = lock_disk(&dir, "data", b).expect("another file");
        drop(held);
        lock_disk(&dir, "data", a).expect("freed");
        drop(other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plan_shows_the_segment_nic_only_when_asked_for() {
        let s = sdk("segment");
        let avd = s.env.load("phone").expect("load");
        let plain = BootPlan::new(&avd, &Opts::default(), None);
        assert!(plain.net_segment.is_none() && !plain.to_string().contains("segment   eth1"), "unlinked devices are unchanged");
        let spec: emu_proto::segment::SegmentSpec = "dir=/tmp/seg/pair,subnet=3,member=1".parse().expect("spec");
        let linked = BootPlan::new(&avd, &Opts { net_segment: Some(spec), ..Opts::default() }, None);
        assert!(linked.to_string().contains("segment   eth1 at 10.77.3.2 on the link in /tmp/seg/pair, member 1"), "{linked}");
        // The NAT's NIC is still there, and it is still the first.
        assert!(linked.devices().contains(&"virtio-net (link only)"));
    }

    /// x86_64 images get stock's x86 board (software mode, #55): the console on the first 8250
    /// UART and the disks on PCI, where the image's fstab looks for them.
    #[test]
    fn an_x86_64_image_gets_stocks_x86_board() {
        let s = sdk("x86");
        let boot_devices =
            |p: &BootPlan| p.bootconfig.entries().iter().find(|(k, _)| k == "androidboot.boot_devices").map(|(_, v)| v.clone());
        let x86 = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), Some(PathBuf::from("/r/lib64")));
        let arm = BootPlan::new(&s.env.load("phone").expect("load"), &Opts::default(), None);
        assert!(x86.cmdline.starts_with("8250.nr_uarts=1 no_timer_check console=ttyS0,38400 "), "{}", x86.cmdline);
        assert!(!x86.cmdline.contains("ttyAMA0"), "{}", x86.cmdline);
        // KFENCE's sampling flips a static key twice a second, patching kernel text that
        // other vCPUs may be running.
        assert!(x86.cmdline.contains(" kfence.sample_interval=0"), "{}", x86.cmdline);
        assert!(!arm.cmdline.contains("kfence"), "only software mode needs it: {}", arm.cmdline);
        // Interrupt time counts against the thread it interrupts, so real-time throttling works (#5009).
        assert!(x86.cmdline.split(' ').any(|w| w == "tsc=noirqtime"), "{}", x86.cmdline);
        assert_eq!(boot_devices(&x86).as_deref(), Some(emu_vmm::layout::x86::BOOT_DEVICES));
        // What `-dry-run` says runs the guest is what would.
        let board = |b| {
            let mut plan = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
            plan.x86_board = Some(b);
            plan.devices().join(", ")
        };
        assert!(board(X86Board::Native).contains("simee's own x86 board (8250 UART, RTC, goldfish battery), CPU on KVM"));
        assert!(!board(X86Board::Native).contains("QEMU") && !board(X86Board::Native).contains("TCG"));
        assert!(board(X86Board::Soft).contains("goldfish battery), on simee's own x86-64 CPU"));
        assert!(x86.to_string().contains("simee's own on x86_64 Linux, on KVM or without it on simee's own x86-64 CPU"), "{x86}");
        assert!(arm.to_string().contains("PL011") && !arm.to_string().contains("x86 board"), "{arm}");
        assert!(x86.to_string().contains("userdata  pci 00:05.0 "), "{x86}");
        assert_eq!(boot_devices(&arm).as_deref(), Some("a003600.virtio_mmio"));
        // The display's refresh rate is the AVD's `hw.lcd.vsync`, as stock reads it.
        let vsync = |p: &BootPlan| p.bootconfig.entries().iter().find(|(k, _)| k == "androidboot.qemu.vsync").map(|(_, v)| v.clone());
        assert_eq!(vsync(&x86).as_deref(), Some("60"));
        let config = s.env.load("x86").expect("load").dir.join("config.ini");
        let mut text = std::fs::read_to_string(&config).expect("config");
        text.push_str("hw.lcd.vsync=30\n");
        std::fs::write(&config, text).expect("config");
        let slow = BootPlan::new(&s.env.load("x86").expect("load"), &Opts::default(), None);
        assert_eq!(vsync(&slow).as_deref(), Some("30"));
        assert!(arm.cmdline.contains("console=ttyAMA0"));
        let _ = std::fs::remove_dir_all(&s.root);
    }
}
