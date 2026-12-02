//! An Android device's memory as emu sees it (#776): the emu process's resident memory on the
//! host, and, with `-balloon`, the virtio-balloon's size and target and the guest's own
//! statistics (free, available, total), which the balloon's stats queue carries.
//!
//! The console line ([`Report::to_line`], [`Report::parse_line`]) is how emu's console answers
//! `memory` and `memory target <MiB>` (a simee extension; the stock console has neither) to
//! `sim-android`, and so to the API's `memory` method.

/// Where the balloon is: emu started without one, a balloon the guest's driver hasn't taken
/// yet (still booting, or a kernel without `virtio_balloon`), or one the driver runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Balloon {
    /// emu was started without `-balloon`.
    None,
    /// The device is there but no driver has it running.
    Waiting,
    /// The guest has booted with no balloon driver loaded, and simee couldn't load one (no root
    /// shell, or no `virtio_balloon.ko` in the image): the balloon will wait for good. Only
    /// `sim-android` says this, after [`LOAD_DRIVER`]; emu's console says `waiting`.
    NoDriver,
    /// The guest's driver has the device running.
    Active,
}

impl Balloon {
    pub fn name(self) -> &'static str {
        match self {
            Balloon::None => "none",
            Balloon::Waiting => "waiting",
            Balloon::NoDriver => "no_driver",
            Balloon::Active => "active",
        }
    }

    pub fn parse(s: &str) -> Option<Balloon> {
        [Balloon::None, Balloon::Waiting, Balloon::NoDriver, Balloon::Active].into_iter().find(|b| b.name() == s)
    }
}

/// [`REPORTING_ORDER`]'s text, for [`LOAD_DRIVER`] to build on.
macro_rules! reporting_order {
    () => {
        "case $(getconf PAGESIZE) in 4096) o=2;; 16384) o=0;; *) o=;; esac; \
[ -z \"$o\" ] || { echo $o > /sys/module/page_reporting/parameters/page_reporting_order; } 2>/dev/null; "
    };
}

/// The guest shell command (`adb shell`) that loads the balloon's driver when the guest has booted
/// without it (#914). Stock images build `virtio_balloon` as a module in `system_dlkm` and never
/// load it: their boot loads the modules `modules.load` lists (first stage's, then the vendor's
/// `dlkm_loader`), the stock board has no balloon so none lists it, and ueventd's modalias
/// loading is off. As root (adbd's uid 0, or `su 0`, which google_apis images have) it runs
/// `modprobe -d <dir> virtio_balloon` from the first module directory that has it. Prints one
/// `@balloon:` line that [`DriverLoad::parse`] reads. Once loaded, and when the driver was bound
/// already (a guest that booted with one, or loaded it before this order existed),
/// [`REPORTING_ORDER`] sizes free page reporting to the host's page, as root where there is one.
pub const LOAD_DRIVER: &str = concat!(
    "if [ -d /sys/bus/virtio/drivers/virtio_balloon ]; then r=; if [ \"$(id -u)\" != 0 ] && su 0 true 2>/dev/null; then r='su 0'; fi; \
$r sh -c '",
    reporting_order!(),
    "'; echo @balloon:bound; \
elif [ \"$(getprop sys.boot_completed)\" != 1 ]; then echo @balloon:booting; \
else r=; if [ \"$(id -u)\" != 0 ]; then if su 0 true 2>/dev/null; then r='su 0'; else echo @balloon:noroot; exit 0; fi; fi; \
$r sh -c 'for d in /system_dlkm/lib/modules /vendor/lib/modules /system/lib/modules; do \
if [ -f $d/virtio_balloon.ko ]; then if modprobe -d $d virtio_balloon; then ",
    reporting_order!(),
    "echo @balloon:loaded; else echo @balloon:failed; fi; exit 0; fi; \
done; echo @balloon:nomodule'; fi"
);

/// The kernel's free page reporting order (`mm/page_reporting.c`), writable at run time; it is
/// read at each reporting pass.
pub const REPORTING_ORDER_KNOB: &str = "/sys/module/page_reporting/parameters/page_reporting_order";

/// Part of [`LOAD_DRIVER`], run as root right after the module loads (#997): report free memory
/// in blocks of the host's 16 KiB page (order 2 on a 4 KiB-page guest, 0 on a 16 KiB one), the
/// granule emu gives back. The driver leaves the kernel's default, `pageblock_order` (4 MiB on
/// API 36), and the kernel reports nothing while a zone's free memory is under its low
/// watermark plus 32 such blocks (128 MiB more): a settled Android guest stays under that, so
/// nothing was ever reported. At order 2 the margin is 512 KiB. Measured on an API 36 phone
/// (docs/android.md "Where an idle emu's memory goes"): 109 MB reported and given back within
/// 45 s of the change, where order 10 had reported nothing in the 6 minutes since boot. Other page sizes
/// keep the kernel's order.
pub const REPORTING_ORDER: &str = reporting_order!();

/// What [`LOAD_DRIVER`] found or did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverLoad {
    /// The driver was there already (built in, or loaded before).
    Bound,
    /// The guest hasn't finished booting: try again later.
    Booting,
    /// `modprobe` loaded it just now.
    Loaded,
    /// No root shell to load it with (a google_play image, a user build).
    NoRoot,
    /// No `virtio_balloon.ko` in the module directories.
    NoModule,
    /// `modprobe` refused it.
    Failed,
}

impl DriverLoad {
    /// The `@balloon:` line in [`LOAD_DRIVER`]'s output; `None` when there is none (adb failed).
    pub fn parse(out: &str) -> Option<DriverLoad> {
        out.lines().find_map(|l| match l.trim().strip_prefix("@balloon:")? {
            "bound" => Some(DriverLoad::Bound),
            "booting" => Some(DriverLoad::Booting),
            "loaded" => Some(DriverLoad::Loaded),
            "noroot" => Some(DriverLoad::NoRoot),
            "nomodule" => Some(DriverLoad::NoModule),
            "failed" => Some(DriverLoad::Failed),
            _ => None,
        })
    }

    /// Where a balloon still waiting after this stands: the guest will never load a driver on
    /// its own after one of the failures, so the balloon has no driver for good; a guest still
    /// booting, or a driver that is there (its device may yet start), is still waiting.
    pub fn waiting_balloon(self) -> Balloon {
        match self {
            DriverLoad::NoRoot | DriverLoad::NoModule | DriverLoad::Failed => Balloon::NoDriver,
            DriverLoad::Bound | DriverLoad::Booting | DriverLoad::Loaded => Balloon::Waiting,
        }
    }

    /// Whether to poll for the device to start: only right after this call loaded the module
    /// (its probe takes milliseconds). A driver that was already there and still hasn't started
    /// the device failed its probe; polling would only add a stall to every call.
    pub fn should_poll(self) -> bool {
        self == DriverLoad::Loaded
    }
}

/// What emu's console `memory` reports. Byte counts throughout; `None` is unknown (the host
/// couldn't be read, or the guest hasn't sent that statistic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The emu process's resident memory on the host: guest RAM it has touched and not given
    /// back, plus the VMM and renderer.
    pub host_rss_bytes: Option<u64>,
    /// How much of the guest's RAM the host has resident, read over emu's own mapping of it
    /// (`mincore`). On macOS `host_rss_bytes` and the footprint count these pages twice, once
    /// for the host's mapping and once for the VM's ([`single_count`]). `None` when emu can't
    /// read it (software mode has no mapping of its own; an older emu doesn't report it).
    pub guest_ram_resident_bytes: Option<u64>,
    pub balloon: Balloon,
    /// Whether the guest's driver took free page reporting (pages it reports free go back to
    /// the host).
    pub reporting: bool,
    /// What the balloon holds now (the driver's `actual`).
    pub balloon_bytes: u64,
    /// What the host asked the balloon to hold.
    pub target_bytes: u64,
    /// Bytes the guest reported free since the device started.
    pub reported_bytes: u64,
    /// Bytes of host memory the balloon gave back (reported plus inflated).
    pub released_bytes: u64,
    /// The guest's `MemTotal`, `MemFree`, `MemAvailable` and page cache, from its last statistics.
    pub guest_total_bytes: Option<u64>,
    pub guest_free_bytes: Option<u64>,
    pub guest_available_bytes: Option<u64>,
    pub guest_caches_bytes: Option<u64>,
}

impl Report {
    /// A report for an emu without a balloon: only the host's side.
    pub fn without_balloon(host_rss_bytes: Option<u64>) -> Report {
        Report {
            host_rss_bytes,
            guest_ram_resident_bytes: None,
            balloon: Balloon::None,
            reporting: false,
            balloon_bytes: 0,
            target_bytes: 0,
            reported_bytes: 0,
            released_bytes: 0,
            guest_total_bytes: None,
            guest_free_bytes: None,
            guest_available_bytes: None,
            guest_caches_bytes: None,
        }
    }

    /// One `key=value` line: `host_rss`, `guest_ram_resident`, `balloon` (none, waiting or active), `reporting` (0 or
    /// 1), `balloon_bytes`, `target`, `reported`, `released`, `guest_total`, `guest_free`,
    /// `guest_available`, `guest_caches`; bytes, `-` when unknown.
    pub fn to_line(&self) -> String {
        format!(
            "host_rss={} guest_ram_resident={} balloon={} reporting={} balloon_bytes={} target={} reported={} released={} guest_total={} guest_free={} \
             guest_available={} guest_caches={}",
            opt(self.host_rss_bytes),
            opt(self.guest_ram_resident_bytes),
            self.balloon.name(),
            u8::from(self.reporting),
            self.balloon_bytes,
            self.target_bytes,
            self.reported_bytes,
            self.released_bytes,
            opt(self.guest_total_bytes),
            opt(self.guest_free_bytes),
            opt(self.guest_available_bytes),
            opt(self.guest_caches_bytes),
        )
    }

    /// Parses [`Report::to_line`]'s line. Unknown keys are skipped (a newer emu may add some); a
    /// missing or malformed known key is an error naming it.
    pub fn parse_line(line: &str) -> Result<Report, String> {
        let get = |key: &str| -> Result<&str, String> {
            line.split_whitespace()
                .find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
                .ok_or_else(|| format!("memory: no `{key}` in `{line}`"))
        };
        let num = |key: &str| -> Result<u64, String> {
            let v = get(key)?;
            v.parse::<u64>().map_err(|_| format!("memory: bad `{key}={v}`"))
        };
        let maybe = |key: &str| -> Result<Option<u64>, String> { if get(key)? == "-" { Ok(None) } else { num(key).map(Some) } };
        let balloon = get("balloon")?;
        Ok(Report {
            host_rss_bytes: maybe("host_rss")?,
            // Added after `host_rss`: an older emu's line has none, which reads as unknown.
            guest_ram_resident_bytes: if get("guest_ram_resident").is_ok() { maybe("guest_ram_resident")? } else { None },
            balloon: Balloon::parse(balloon).ok_or_else(|| format!("memory: bad `balloon={balloon}`"))?,
            reporting: num("reporting")? != 0,
            balloon_bytes: num("balloon_bytes")?,
            target_bytes: num("target")?,
            reported_bytes: num("reported")?,
            released_bytes: num("released")?,
            guest_total_bytes: maybe("guest_total")?,
            guest_free_bytes: maybe("guest_free")?,
            guest_available_bytes: maybe("guest_available")?,
            guest_caches_bytes: maybe("guest_caches")?,
        })
    }
}

/// Whether `os` (a `std::env::consts::OS` name) reports a VM's resident guest RAM twice in a
/// process's memory figure. Only macOS does: `phys_footprint` counts the pages once for the
/// host's mapping and once for the VM's. Linux KVM maps the guest RAM once, so what a sampler
/// reads there is already single-counted and nothing comes off (#1016).
pub fn double_counts_guest_ram(os: &str) -> bool {
    os == "macos"
}

/// A device's host memory with its guest RAM counted once. Where the host double-counts it
/// ([`double_counts_guest_ram`]) the resident guest pages are in the process's footprint (and RSS)
/// twice, once per mapping (docs/android.md "Where an idle emu's memory goes"); `guest_resident`
/// is what emu measured over its own mapping, and the second count is subtracted. Without a
/// measurement, or where the host counts once, the figure stands, and the subtraction never takes
/// more than the footprint holds.
pub fn single_count(footprint_bytes: u64, guest_resident: Option<u64>, host_double_counts: bool) -> u64 {
    if !host_double_counts {
        return footprint_bytes;
    }
    footprint_bytes.saturating_sub(guest_resident.unwrap_or(0))
}

/// `memory resident`'s reply line: `guest_ram_resident=<bytes>`, `-` when unknown.
pub fn resident_line(guest_resident: Option<u64>) -> String {
    format!("guest_ram_resident={}", opt(guest_resident))
}

/// The bytes in `memory resident`'s reply; `None` for `-` or anything else (an older emu answers
/// with its usage error).
pub fn parse_resident_line(line: &str) -> Option<u64> {
    line.trim().strip_prefix("guest_ram_resident=")?.parse().ok()
}

fn opt(v: Option<u64>) -> String {
    v.map_or_else(|| "-".into(), |v| v.to_string())
}

/// The balloon's target is set in 4 KiB pages (virtio's `num_pages`, a 32-bit count).
pub const PAGE_BYTES: u64 = 4096;

/// The console command that asks the balloon to hold `mib` MiB (0 lets it all go).
pub fn target_command(mib: u64) -> Result<String, String> {
    target_pages(mib)?;
    Ok(format!("memory target {mib}"))
}

/// `mib` MiB in balloon pages, refused past what virtio's 32-bit page count holds.
pub fn target_pages(mib: u64) -> Result<u32, String> {
    mib.checked_mul((1 << 20) / PAGE_BYTES)
        .and_then(|p| u32::try_from(p).ok())
        .ok_or_else(|| format!("a balloon target of {mib} MiB is past the 16 TiB virtio's page count holds"))
}

/// What the balloon always leaves the guest: the larger of 256 MiB and a tenth of its memory.
pub fn target_headroom(total: u64) -> u64 {
    (256 << 20).max(total / 10)
}

/// Why a target of `mib` MiB can't go to a guest booted with `ram_bytes` of RAM whose kernel
/// reports `mem_total` (`MemTotal`, known once the driver sends its first statistics): the
/// balloon would leave it less than [`target_headroom`]. The bound holds from boot, before the
/// guest's own total is known, so a target set while the balloon waits can't outgrow the guest.
/// `None` when it fits.
pub fn target_refusal(mib: u64, ram_bytes: u64, mem_total: Option<u64>) -> Option<String> {
    let total = mem_total.map_or(ram_bytes, |t| t.min(ram_bytes));
    let most = total.saturating_sub(target_headroom(total));
    (mib.saturating_mul(1 << 20) > most).then(|| {
        format!(
            "a balloon target of {mib} MiB leaves the guest's {} MiB less than {} MiB; give at most {} MiB",
            total >> 20,
            target_headroom(total) >> 20,
            most >> 20
        )
    })
}

/// The resident set in bytes from `/proc/<pid>/status`'s text (`VmRSS:  1234 kB`).
pub fn rss_from_proc_status(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// The resident set in bytes from `ps -o rss=`'s output (KiB).
pub fn rss_from_ps(out: &str) -> Option<u64> {
    out.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> Report {
        Report {
            host_rss_bytes: Some(1_500_000_000),
            guest_ram_resident_bytes: Some(1_200_000_000),
            balloon: Balloon::Active,
            reporting: true,
            balloon_bytes: 256 << 20,
            target_bytes: 256 << 20,
            reported_bytes: 3 << 30,
            released_bytes: (3 << 30) + (256 << 20),
            guest_total_bytes: Some(2 << 30),
            guest_free_bytes: Some(900 << 20),
            guest_available_bytes: Some(1200 << 20),
            guest_caches_bytes: Some(300 << 20),
        }
    }

    #[test]
    fn the_line_round_trips_with_and_without_a_balloon() {
        for r in [active(), Report::without_balloon(Some(4096)), Report::without_balloon(None)] {
            assert_eq!(Report::parse_line(&r.to_line()), Ok(r.clone()), "{}", r.to_line());
        }
        let none = Report::without_balloon(None).to_line();
        assert!(none.starts_with("host_rss=- guest_ram_resident=- balloon=none reporting=0 "), "{none}");
        assert!(none.ends_with("guest_caches=-"), "{none}");
    }

    #[test]
    fn an_older_emus_line_has_no_guest_ram_resident() {
        let old = active().to_line().replace("guest_ram_resident=1200000000 ", "");
        assert_eq!(Report::parse_line(&old).map(|r| r.guest_ram_resident_bytes), Ok(None));
    }

    #[test]
    fn the_resident_line_round_trips() {
        assert_eq!(parse_resident_line(&resident_line(Some(1750 << 20))), Some(1750 << 20));
        assert_eq!(parse_resident_line(&resident_line(None)), None);
        assert_eq!(parse_resident_line("KO: usage: memory | memory target <MiB>"), None);
    }

    #[test]
    fn the_second_count_of_guest_ram_comes_off_once() {
        // #997's idle 2 GB emu: 4078 MB by phys_footprint, 1750 MB of guest RAM resident.
        assert_eq!(single_count(4078, Some(1750), true), 2328);
        assert_eq!(single_count(4078, None, true), 4078, "unmeasured: unchanged");
        assert_eq!(single_count(1000, Some(1750), true), 0, "never below zero");
    }

    #[test]
    fn a_linux_style_sample_is_not_reduced() {
        assert!(double_counts_guest_ram("macos"));
        assert!(!double_counts_guest_ram("linux"));
        assert!(!double_counts_guest_ram("windows"));
        // KVM maps guest RAM once: a reported resident size is already inside the footprint once.
        assert_eq!(single_count(4078, Some(1750), double_counts_guest_ram("linux")), 4078);
    }

    #[test]
    fn parsing_skips_new_keys_and_names_bad_ones() {
        let line = format!("{} pressure=low", active().to_line());
        assert_eq!(Report::parse_line(&line), Ok(active()));
        let missing = active().to_line().replace("target=268435456 ", "");
        assert!(Report::parse_line(&missing).expect_err("no target").contains("no `target`"));
        let bad = active().to_line().replace("balloon=active", "balloon=popped");
        assert!(Report::parse_line(&bad).expect_err("bad state").contains("bad `balloon=popped`"));
        let bad = active().to_line().replace("released=", "released=x");
        assert!(Report::parse_line(&bad).expect_err("bad number").contains("bad `released="));
        // `balloon_bytes` is its own key: `balloon=` doesn't match it, nor it `balloon=`.
        assert_eq!(Report::parse_line(&active().to_line()).map(|r| r.balloon_bytes), Ok(256 << 20));
    }

    #[test]
    fn no_driver_is_a_state_of_its_own() {
        let mut r = active();
        r.balloon = Balloon::NoDriver;
        assert!(r.to_line().contains(" balloon=no_driver "), "{}", r.to_line());
        assert_eq!(Report::parse_line(&r.to_line()), Ok(r));
        assert_eq!(Balloon::parse("waiting"), Some(Balloon::Waiting));
    }

    #[test]
    fn the_driver_load_reads_its_marker_line() {
        for (out, load) in [
            ("@balloon:bound\n", DriverLoad::Bound),
            ("@balloon:booting\n", DriverLoad::Booting),
            ("@balloon:loaded\n", DriverLoad::Loaded),
            ("@balloon:noroot\n", DriverLoad::NoRoot),
            ("@balloon:nomodule\n", DriverLoad::NoModule),
            // modprobe's own complaint comes first, on stderr merged in.
            ("modprobe: failed to load virtio_balloon\r\n@balloon:failed\r\n", DriverLoad::Failed),
        ] {
            assert_eq!(DriverLoad::parse(out), Some(load), "{out:?}");
        }
        assert_eq!(DriverLoad::parse("error: device offline\n"), None);
        assert_eq!(DriverLoad::parse("@balloon:popped\n"), None);
        // Failures leave no driver for good; the rest are still waiting.
        assert_eq!(DriverLoad::NoRoot.waiting_balloon(), Balloon::NoDriver);
        assert_eq!(DriverLoad::NoModule.waiting_balloon(), Balloon::NoDriver);
        assert_eq!(DriverLoad::Failed.waiting_balloon(), Balloon::NoDriver);
        assert_eq!(DriverLoad::Booting.waiting_balloon(), Balloon::Waiting);
        assert_eq!(DriverLoad::Loaded.waiting_balloon(), Balloon::Waiting);
        assert!(DriverLoad::Loaded.should_poll());
        for load in [DriverLoad::Bound, DriverLoad::Booting, DriverLoad::NoRoot, DriverLoad::NoModule, DriverLoad::Failed] {
            assert!(!load.should_poll(), "{load:?}");
        }
    }

    /// The command is one line for `adb shell`, looks in system_dlkm first (where API 36 keeps
    /// the module), and has no single quote inside the part it hands `sh -c`.
    #[test]
    fn the_load_command_is_one_shell_line_rooted_at_system_dlkm() {
        assert!(!LOAD_DRIVER.contains('\n'));
        assert!(LOAD_DRIVER.contains("for d in /system_dlkm/lib/modules "));
        assert!(LOAD_DRIVER.contains("modprobe -d $d virtio_balloon"));
        let inner = LOAD_DRIVER.split("sh -c '").nth(2).expect("the loader's inner script");
        assert_eq!(inner.matches('\'').count(), 1, "only the closing quote: {inner}");
        for marker in ["bound", "booting", "loaded", "noroot", "nomodule", "failed"] {
            assert!(LOAD_DRIVER.contains(&format!("echo @balloon:{marker}")), "{marker}");
        }
    }

    /// A scratch directory holding a fake `getconf` that answers only `getconf PAGESIZE` (with
    /// `page_size`; anything else fails, as a typo'd name would on a device) and a knob file.
    #[cfg(unix)]
    fn order_dir(tag: &str, page_size: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-order-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let fake = dir.join("getconf");
        let body = format!("#!/bin/sh\n[ \"$1\" = PAGESIZE ] || exit 1\necho {page_size}\n");
        std::fs::write(&fake, body).expect("getconf");
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
        std::fs::write(dir.join("order"), "10\n").expect("knob");
        dir
    }

    /// Runs `script` under the host's `sh` with `dir` first on `PATH`; returns stdout and stderr (the
    /// exit status is the last command's: 2 when the knob is missing, which nothing reads).
    #[cfg(unix)]
    fn run_sh(dir: &std::path::Path, script: &str) -> (String, String) {
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let out = std::process::Command::new("sh").args(["-c", script]).env("PATH", path).output().expect("sh");
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// Runs [`REPORTING_ORDER`] with a fake `getconf` answering `page_size`, against a temporary
    /// file in place of the sysfs knob; returns what it wrote.
    #[cfg(unix)]
    fn reporting_order_for(page_size: &str) -> String {
        let dir = order_dir(page_size, page_size);
        let knob = dir.join("order");
        let (_, err) = run_sh(&dir, &REPORTING_ORDER.replace(REPORTING_ORDER_KNOB, &knob.display().to_string()));
        assert_eq!(err, "");
        let got = std::fs::read_to_string(&knob).expect("knob").trim().to_owned();
        let _ = std::fs::remove_dir_all(&dir);
        got
    }

    /// A kernel without the knob (API 31-33, kernel 5.10): the shell's own "No such file" error
    /// comes from the redirect, so it must be inside the silenced group.
    #[cfg(unix)]
    #[test]
    fn a_kernel_without_the_knob_prints_nothing() {
        let dir = order_dir("noknob", "4096");
        let missing = dir.join("absent/order");
        let (out, err) = run_sh(&dir, &REPORTING_ORDER.replace(REPORTING_ORDER_KNOB, &missing.display().to_string()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((out.as_str(), err.as_str()), ("", ""));
    }

    /// The fake answers `PAGESIZE` alone, so the snippet asking for anything else sets nothing.
    #[cfg(unix)]
    #[test]
    fn the_order_asks_getconf_for_pagesize_and_nothing_else() {
        let dir = order_dir("strict", "4096");
        let knob = dir.join("order");
        let wrong = REPORTING_ORDER.replace("PAGESIZE", "PAGE_SIZE").replace(REPORTING_ORDER_KNOB, &knob.display().to_string());
        run_sh(&dir, &wrong);
        let got = std::fs::read_to_string(&knob).expect("knob");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.trim(), "10");
    }

    /// A guest whose driver is bound already never loads it, but gets the order all the same.
    #[cfg(unix)]
    #[test]
    fn a_bound_driver_gets_the_reporting_order_too() {
        let dir = order_dir("bound", "4096");
        let knob = dir.join("order");
        // A `su` that runs its command, first on PATH, so the host's own is never asked.
        let su = dir.join("su");
        std::fs::write(&su, "#!/bin/sh\nshift\nexec \"$@\"\n").expect("su");
        std::fs::set_permissions(&su, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
        let script = LOAD_DRIVER
            .replace("/sys/bus/virtio/drivers/virtio_balloon", &dir.display().to_string())
            .replace(REPORTING_ORDER_KNOB, &knob.display().to_string());
        let (out, err) = run_sh(&dir, &script);
        let got = std::fs::read_to_string(&knob).expect("knob");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.trim(), "@balloon:bound");
        assert_eq!(err, "");
        assert_eq!(got.trim(), "2");
    }

    /// #997: a settled guest keeps its free memory under the default reporting threshold (its
    /// low watermark plus 32 blocks of `pageblock_order`, 4 MiB on API 36), so nothing was ever
    /// reported. Loading the driver sets the order to the host's 16 KiB page: 2 on a 4 KiB-page
    /// guest, 0 on a 16 KiB one; any other page size keeps the kernel's choice.
    #[cfg(unix)]
    #[test]
    fn loading_the_driver_reports_free_memory_in_16k_host_pages() {
        assert_eq!(reporting_order_for("4096"), "2");
        assert_eq!(reporting_order_for("16384"), "0");
        assert_eq!(reporting_order_for("65536"), "10", "left as the kernel set it");
        let inner = LOAD_DRIVER.split("sh -c '").nth(2).expect("the loader's inner script");
        let loaded = inner.split("then ").find(|s| s.starts_with(REPORTING_ORDER)).expect("set right after modprobe succeeds");
        assert!(loaded[REPORTING_ORDER.len()..].starts_with("echo @balloon:loaded"), "{loaded}");
        assert!(!REPORTING_ORDER.contains('\''), "it runs inside sh -c '...'");
    }

    #[test]
    fn targets_are_mib_in_4k_pages_and_checked() {
        assert_eq!(target_pages(0), Ok(0));
        assert_eq!(target_pages(1), Ok(256));
        assert_eq!(target_pages(1024), Ok(262_144));
        assert!(target_pages(16 << 20).expect_err("16 TiB").contains("past the 16 TiB"));
        assert_eq!(target_command(512), Ok("memory target 512".into()));
        assert!(target_command(u64::MAX).is_err());
        assert_eq!(target_refusal(512, 2 << 30, Some(2 << 30)), None);
        assert_eq!(target_refusal(1792, 2 << 30, None), None, "2 GiB less 256 MiB of headroom");
        let over = target_refusal(1793, 2 << 30, None).expect("past the headroom, total unknown");
        assert!(over.contains("leaves the guest's 2048 MiB less than 256 MiB; give at most 1792 MiB"), "{over}");
        assert!(target_refusal(999_999, 2 << 30, None).is_some(), "bounded by RAM before MemTotal is known");
        // The kernel's MemTotal (RAM less what it reserves) tightens the bound once known.
        assert!(target_refusal(1792, 2 << 30, Some(1900 << 20)).is_some());
        assert_eq!(target_refusal(1644, 2 << 30, Some(1900 << 20)), None);
        // Larger guests keep a tenth.
        assert_eq!(target_headroom(8 << 30), (8 << 30) / 10);
        assert!(target_refusal(7372, 8 << 30, None).is_none());
        assert!(target_refusal(7373, 8 << 30, None).is_some());
    }

    #[test]
    fn rss_reads_proc_and_ps() {
        assert_eq!(rss_from_proc_status("Name:\temu\nVmPeak:\t 9 kB\nVmRSS:\t  1234 kB\nVmData: 1 kB\n"), Some(1234 * 1024));
        assert_eq!(rss_from_proc_status("Name:\temu\n"), None);
        assert_eq!(rss_from_ps("  52344\n"), Some(52344 * 1024));
        assert_eq!(rss_from_ps(""), None);
    }
}
