//! Android fault injection (#165): the conditions `fault` puts a device in and takes it out of,
//! as the adb shell commands that do it, and `fault_state`'s reading of what is active. No I/O:
//! `sim-api`'s `android_fault.rs` runs the commands over adb.
//!
//! - Doze and app standby: `dumpsys deviceidle force-idle deep` (or `light`) / `unforce`,
//!   `am set-standby-bucket <package> <bucket>`, `am set-inactive <package> true|false`.
//! - Battery saver, data saver and thermal: `settings put global low_power 1|0`,
//!   `cmd netpolicy set restrict-background true|false`, `cmd thermalservice override-status <n>`
//!   / `reset`.
//! - Lifecycle stress: `settings put global always_finish_activities 1|0`,
//!   `am send-trim-memory <process> <level>`, `am kill <package>`.
//! - Storage: a ballast file on `/data` ([`BALLAST`]) sized from `df` to leave a target free.
//!
//! - Packages: `pm disable-user` / `pm enable`, `pm hide` / `pm unhide`, `cmd app_hibernation
//!   set-state` (API 31+).
//! - System: `setenforce 0|1` and `mount -o remount,ro|rw /data` (both need root), and memory
//!   pressure from a process that holds [`MEMORY_FILE`]'s megabytes (a shell variable).
//! - Kill profiles: `kill_profile.rs`, named recipes of these kinds and a few more steps.
//!
//! Doze and battery saver both need the framework to think the device runs on battery, so turning
//! either on first runs `dumpsys battery unplug`; once neither is on, `dumpsys battery reset` gives
//! the framework the emulator's own battery back ([`replug`]).
//!
//! What simee changed per app (a standby bucket, with the one it replaced, and inactive) is kept in
//! a [`Record`], so `fault_state` can say which apps it touched and a reset puts them back.

use serde::{Deserialize, Serialize};

/// One shell command, as its words: adb's `exec` quotes each for the guest's shell.
pub type Argv = Vec<String>;

/// The ballast file `storage_fill` makes: under `/data/local/tmp`, which the shell user may write.
pub const BALLAST: &str = "/data/local/tmp/simee-ballast";

/// Where `memory_pressure` records its holder: its pid and the megabytes it holds, one line.
pub const MEMORY_FILE: &str = "/data/local/tmp/simee-memory-pressure";

/// The holder's progress file: `READY` once it holds the memory.
pub const MEMORY_LOG: &str = "/data/local/tmp/simee-memory-pressure.log";

/// How long a holder lives when nothing stops it, so a lost record never leaves memory held for good.
pub const MEMORY_HOLD_SECS: u32 = 3600;

/// The most `memory_pressure` asks for, in MiB.
pub const MEMORY_MAX_MB: u32 = 8192;

/// The partition `storage_fill` fills and `fault_state` reports: apps' data.
pub const STORAGE: &str = "/data";

fn argv(words: &[&str]) -> Argv {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// What `fault` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Doze,
    StandbyBucket,
    Inactive,
    BatterySaver,
    DataSaver,
    Thermal,
    AlwaysFinishActivities,
    TrimMemory,
    Kill,
    StorageFill,
    PackageDisable,
    PackageHide,
    SelinuxPermissive,
    ReadonlyData,
    MemoryPressure,
    Hibernate,
    KillProfile,
    Reset,
}

impl Kind {
    pub const ALL: [Kind; 18] = [
        Kind::Doze,
        Kind::StandbyBucket,
        Kind::Inactive,
        Kind::BatterySaver,
        Kind::DataSaver,
        Kind::Thermal,
        Kind::AlwaysFinishActivities,
        Kind::TrimMemory,
        Kind::Kill,
        Kind::StorageFill,
        Kind::PackageDisable,
        Kind::PackageHide,
        Kind::SelinuxPermissive,
        Kind::ReadonlyData,
        Kind::MemoryPressure,
        Kind::Hibernate,
        Kind::KillProfile,
        Kind::Reset,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Doze => "doze",
            Kind::StandbyBucket => "standby_bucket",
            Kind::Inactive => "inactive",
            Kind::BatterySaver => "battery_saver",
            Kind::DataSaver => "data_saver",
            Kind::Thermal => "thermal",
            Kind::AlwaysFinishActivities => "always_finish_activities",
            Kind::TrimMemory => "trim_memory",
            Kind::Kill => "kill",
            Kind::StorageFill => "storage_fill",
            Kind::PackageDisable => "package_disable",
            Kind::PackageHide => "package_hide",
            Kind::SelinuxPermissive => "selinux_permissive",
            Kind::ReadonlyData => "readonly_data",
            Kind::MemoryPressure => "memory_pressure",
            Kind::Hibernate => "hibernate",
            Kind::KillProfile => "kill_profile",
            Kind::Reset => "reset",
        }
    }

    pub fn parse(s: &str) -> Result<Kind, String> {
        Kind::ALL.into_iter().find(|k| k.name() == s).ok_or_else(|| {
            let names: Vec<&str> = Kind::ALL.iter().map(|k| k.name()).collect();
            format!("unknown fault kind `{s}` ({})", names.join(", "))
        })
    }

    /// Whether it is a condition that stays until `on: false` or a reset takes it away; the others
    /// (`trim_memory`, `kill`, `reset`) act once.
    pub fn lasting(self) -> bool {
        !matches!(self, Kind::TrimMemory | Kind::Kill | Kind::Reset)
    }

    /// The parameters it reads besides `device` and `kind`; any other is refused, so a parameter
    /// meant for another kind is never silently dropped.
    pub fn params(self) -> &'static [&'static str] {
        match self {
            Kind::Doze => &["on", "light"],
            Kind::BatterySaver | Kind::DataSaver | Kind::AlwaysFinishActivities => &["on"],
            Kind::StandbyBucket => &["on", "bundle_id", "bucket"],
            Kind::Inactive => &["on", "bundle_id"],
            Kind::Thermal => &["on", "status"],
            Kind::TrimMemory => &["bundle_id", "pid", "trim_level"],
            Kind::Kill => &["bundle_id"],
            Kind::StorageFill => &["on", "free_mib"],
            Kind::PackageDisable | Kind::PackageHide | Kind::Hibernate => &["on", "bundle_id"],
            Kind::SelinuxPermissive | Kind::ReadonlyData => &["on"],
            Kind::MemoryPressure => &["on", "mb"],
            Kind::KillProfile => &["on", "bundle_id", "profile"],
            Kind::Reset => &[],
        }
    }
}

/// Every parameter some kind reads, for [`Kind::params`]' check.
pub const PARAMS: &[&str] = &["on", "light", "bundle_id", "pid", "bucket", "status", "trim_level", "free_mib", "mb", "profile"];

/// An app standby bucket `standby_bucket` sets, by name and the number the framework uses.
pub const BUCKETS: &[(&str, u32)] = &[("active", 10), ("working_set", 20), ("frequent", 30), ("rare", 40), ("restricted", 45)];

/// The bucket number of a name in [`BUCKETS`].
pub fn bucket(name: &str) -> Result<u32, String> {
    BUCKETS.iter().find(|(n, _)| *n == name).map(|(_, b)| *b).ok_or_else(|| {
        let names: Vec<&str> = BUCKETS.iter().map(|(n, _)| *n).collect();
        format!("unknown standby bucket `{name}` ({})", names.join(", "))
    })
}

/// A bucket number as `am get-standby-bucket` prints it, by name: [`BUCKETS`]' and the two the
/// framework assigns itself, exempted (5) and never (50); another number as itself.
pub fn bucket_name(n: u32) -> String {
    match n {
        5 => "exempted".into(),
        50 => "never".into(),
        n => BUCKETS.iter().find(|(_, b)| *b == n).map_or_else(|| n.to_string(), |(name, _)| (*name).to_owned()),
    }
}

/// The bucket a reset puts an app back in: the one it had before simee set one, when that is one
/// the shell can set ([`BUCKETS`]), else active.
pub fn restore_bucket(before: Option<u32>) -> u32 {
    before.filter(|b| BUCKETS.iter().any(|(_, n)| n == b)).unwrap_or(10)
}

/// The thermal statuses `cmd thermalservice override-status` takes, in order (0 to 6).
pub const THERMAL: [&str; 7] = ["none", "light", "moderate", "severe", "critical", "emergency", "shutdown"];

/// A thermal status by name or number (0 to 6).
pub fn thermal_status(s: &str) -> Result<u8, String> {
    THERMAL
        .iter()
        .position(|n| *n == s)
        .or_else(|| s.parse::<usize>().ok().filter(|n| *n < THERMAL.len()))
        .map(|n| n as u8)
        .ok_or_else(|| format!("unknown thermal status `{s}` ({}, or 0 to 6)", THERMAL.join(", ")))
}

/// The trim levels `am send-trim-memory` takes by name.
pub const TRIM_LEVELS: [&str; 7] = ["HIDDEN", "RUNNING_MODERATE", "BACKGROUND", "RUNNING_LOW", "MODERATE", "RUNNING_CRITICAL", "COMPLETE"];

/// A trim level as `am` spells it, from any case with `-` or `_` (`running-critical`).
pub fn trim_level(s: &str) -> Result<&'static str, String> {
    let want = s.to_ascii_uppercase().replace('-', "_");
    TRIM_LEVELS.iter().copied().find(|l| *l == want).ok_or_else(|| {
        let names: Vec<String> = TRIM_LEVELS.iter().map(|l| l.to_ascii_lowercase()).collect();
        format!("unknown trim level `{s}` ({})", names.join(", "))
    })
}

/// Whether `s` is an Android package name: dot-separated words of letters, digits and `_`, each
/// starting with a letter. Checked before it reaches a shell line.
pub fn package_ok(s: &str) -> bool {
    !s.is_empty()
        && s.split('.')
            .all(|w| w.starts_with(|c: char| c.is_ascii_alphabetic()) && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn check_package(s: &str) -> Result<(), String> {
    match package_ok(s) {
        true => Ok(()),
        false => Err(format!("`{s}` isn't an Android package name")),
    }
}

/// A trim target: a process by its package (or process) name, or its pid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Package(String),
    Pid(u32),
}

/// One fault to apply, with what its commands need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Doze(bool),
    /// Light Doze, from whatever Doze was forced before.
    LightDoze,
    /// The bucket to put the app in, by number.
    StandbyBucket {
        package: String,
        bucket: u32,
    },
    Inactive {
        package: String,
        on: bool,
    },
    BatterySaver(bool),
    DataSaver(bool),
    /// An overridden status (0 to 6), or `None` to give the thermal service its own back.
    Thermal(Option<u8>),
    AlwaysFinishActivities(bool),
    TrimMemory {
        target: Target,
        level: &'static str,
    },
    Kill {
        package: String,
    },
    /// The ballast file, `bytes` long.
    Fill {
        bytes: u64,
    },
    /// The ballast file removed.
    Unfill,
    /// `pm disable-user` (on) or `pm enable`.
    PackageDisable {
        package: String,
        on: bool,
    },
    /// `pm hide` (on) or `pm unhide`.
    PackageHide {
        package: String,
        on: bool,
    },
    /// App hibernation set or cleared (API 31+).
    Hibernate {
        package: String,
        on: bool,
    },
    /// `setenforce 0` (on) or `1`.
    SelinuxPermissive(bool),
    /// `/data` remounted read-only (on) or read-write.
    ReadonlyData(bool),
    /// A holder of `mb` MiB started (see [`memory_start`]).
    MemoryPressure {
        mb: u32,
    },
    /// The holder stopped.
    MemoryRelease,
}

impl Fault {
    /// The commands that apply it, in order. A package name that isn't one is refused here.
    pub fn commands(&self) -> Result<Vec<Argv>, String> {
        let on = |b: bool| if b { "1" } else { "0" };
        Ok(match self {
            Fault::Doze(true) => vec![argv(&["dumpsys", "battery", "unplug"]), argv(&["dumpsys", "deviceidle", "force-idle", "deep"])],
            Fault::Doze(false) => vec![argv(&["dumpsys", "deviceidle", "unforce"])],
            Fault::LightDoze => vec![
                argv(&["dumpsys", "battery", "unplug"]),
                argv(&["dumpsys", "deviceidle", "unforce"]),
                argv(&["dumpsys", "deviceidle", "force-idle", "light"]),
            ],
            Fault::StandbyBucket { package, bucket } => {
                check_package(package)?;
                let named = BUCKETS.iter().find(|(_, b)| b == bucket).map_or_else(|| bucket.to_string(), |(n, _)| (*n).to_owned());
                vec![argv(&["am", "set-standby-bucket", package, &named])]
            }
            Fault::Inactive { package, on } => {
                check_package(package)?;
                let set = argv(&["am", "set-inactive", package, if *on { "true" } else { "false" }]);
                // No app is idle while the device charges, whatever its bucket.
                if *on { vec![argv(&["dumpsys", "battery", "unplug"]), set] } else { vec![set] }
            }
            Fault::BatterySaver(true) => {
                vec![argv(&["dumpsys", "battery", "unplug"]), argv(&["settings", "put", "global", "low_power", "1"])]
            }
            Fault::BatterySaver(false) => vec![argv(&["settings", "put", "global", "low_power", "0"])],
            Fault::DataSaver(b) => vec![argv(&["cmd", "netpolicy", "set", "restrict-background", if *b { "true" } else { "false" }])],
            Fault::Thermal(Some(n)) => vec![argv(&["cmd", "thermalservice", "override-status", &n.to_string()])],
            Fault::Thermal(None) => vec![argv(&["cmd", "thermalservice", "reset"])],
            Fault::AlwaysFinishActivities(b) => vec![argv(&["settings", "put", "global", "always_finish_activities", on(*b)])],
            Fault::TrimMemory { target, level } => {
                let target = match target {
                    Target::Package(p) => {
                        // A process name may carry `:remote` after its package.
                        let (package, _) = p.split_once(':').unwrap_or((p, ""));
                        check_package(package)?;
                        p.clone()
                    }
                    Target::Pid(pid) => pid.to_string(),
                };
                vec![argv(&["am", "send-trim-memory", &target, level])]
            }
            Fault::Kill { package } => {
                check_package(package)?;
                vec![argv(&["am", "kill", package])]
            }
            Fault::Fill { bytes } => vec![argv(&["fallocate", "-l", &bytes.to_string(), BALLAST])],
            Fault::Unfill => vec![remove_ballast()],
            Fault::PackageDisable { package, on } => {
                check_package(package)?;
                vec![match on {
                    true => argv(&["pm", "disable-user", "--user", "0", package]),
                    false => argv(&["pm", "enable", "--user", "0", package]),
                }]
            }
            Fault::PackageHide { package, on } => {
                check_package(package)?;
                vec![argv(&["pm", if *on { "hide" } else { "unhide" }, "--user", "0", package])]
            }
            Fault::Hibernate { package, on } => {
                check_package(package)?;
                vec![argv(&["cmd", "app_hibernation", "set-state", "--user", "0", package, if *on { "true" } else { "false" }])]
            }
            Fault::SelinuxPermissive(on) => vec![argv(&["setenforce", if *on { "0" } else { "1" }])],
            Fault::ReadonlyData(on) => vec![argv(&["mount", "-o", if *on { "remount,ro" } else { "remount,rw" }, STORAGE])],
            Fault::MemoryPressure { mb } => vec![memory_stop(), memory_start(*mb)?],
            Fault::MemoryRelease => vec![memory_stop()],
        })
    }
}

/// The shell line that starts the memory holder, detached: a subshell reads `mb` MiB (as base64,
/// three quarters of that in random bytes, so the variable holds about `mb`) into a variable,
/// writes `READY` to [`MEMORY_LOG`] and sleeps [`MEMORY_HOLD_SECS`]. Its pid and `mb` go to
/// [`MEMORY_FILE`]. Random bytes don't compress, so zram can't hide them. The subshell drops adb's
/// streams with `exec`: redirections written after the `)` leave mksh holding copies of them (fd 10
/// and up) for as long as it runs, and adb waits for whoever holds its streams.
pub fn memory_start(mb: u32) -> Result<Argv, String> {
    if !(1..=MEMORY_MAX_MB).contains(&mb) {
        return Err(format!("`mb` must be 1 to {MEMORY_MAX_MB} MiB, not {mb}"));
    }
    let bytes = u64::from(mb) * (1 << 20) / 4 * 3;
    let script = format!(
        "rm -f {MEMORY_LOG}; \
         ( exec </dev/null >/dev/null 2>&1; v=$(head -c {bytes} /dev/urandom | base64 | tr -d '\\n'); echo READY > {MEMORY_LOG}; sleep {MEMORY_HOLD_SECS} ) & \
         p=$!; if ! echo \"$p {mb}\" > {MEMORY_FILE}; then kill $p; echo \"simee: can't write {MEMORY_FILE} (is /data read-only?)\" >&2; exit 1; fi"
    );
    Ok(vec!["sh".to_owned(), "-c".to_owned(), script])
}

/// Stops the memory holder and removes its files; nothing running is not an error.
pub fn memory_stop() -> Argv {
    let script = format!("read p m < {MEMORY_FILE} 2>/dev/null && kill $p 2>/dev/null; rm -f {MEMORY_FILE} {MEMORY_LOG}; true");
    vec!["sh".to_owned(), "-c".to_owned(), script]
}

/// `cat` of the holder's progress file, polled until it says [`memory_ready`].
pub fn memory_poll() -> Argv {
    argv(&["cat", MEMORY_LOG])
}

/// Whether the holder says it holds the memory.
pub fn memory_ready(output: &str) -> bool {
    output.lines().any(|l| l.trim() == "READY")
}

/// `getenforce`: `Enforcing`, `Permissive` or `Disabled`.
pub fn getenforce() -> Argv {
    argv(&["getenforce"])
}

/// Whether `getenforce`'s output says SELinux is permissive; `None` when it says nothing readable.
pub fn parse_selinux(output: &str) -> Option<String> {
    let w = output.split_whitespace().next()?.to_ascii_lowercase();
    matches!(w.as_str(), "enforcing" | "permissive" | "disabled").then_some(w)
}

/// A mount point's options from `/proc/mounts` text: whether [`STORAGE`] is mounted read-only.
pub fn parse_data_readonly(mounts: &str) -> Option<bool> {
    mounts.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(1) == Some(&STORAGE)).then(|| f.get(3).is_some_and(|o| o.split(',').any(|o| o == "ro")))
    })
}

/// `grep` of `/proc/mounts` for [`STORAGE`], as one argv for `sh -c`.
pub fn data_mount() -> Argv {
    argv(&["sh", "-c", "grep ' /data ' /proc/mounts"])
}

/// `rm -f` of the ballast: run before a fill too, so `df` reads the space without it.
pub fn remove_ballast() -> Argv {
    argv(&["rm", "-f", BALLAST])
}

/// `df` of [`STORAGE`] in 1 KiB blocks, one line per filesystem (`-P`).
pub fn df() -> Argv {
    argv(&["df", "-Pk", STORAGE])
}

/// `am get-standby-bucket <package>`: the bucket an app is in, read before simee first sets one.
pub fn get_bucket(package: &str) -> Result<Argv, String> {
    check_package(package)?;
    Ok(argv(&["am", "get-standby-bucket", package]))
}

/// `dumpsys battery reset`, once neither doze, battery saver, a kill profile nor an app simee made
/// inactive needs the device on battery.
pub fn replug(state: &State, record: &Record) -> Option<Argv> {
    let idle_app = record.packages.iter().any(|p| p.inactive);
    (!record.unplugged && state.doze != Some(true) && state.battery_saver != Some(true) && !idle_app)
        .then(|| argv(&["dumpsys", "battery", "reset"]))
}

/// A partition's size and free space, from `df`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Storage {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// `df -Pk`'s report: its last line's 1 KiB block counts (total, used, available).
pub fn parse_df(text: &str) -> Option<Storage> {
    text.lines().rev().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| fields.get(i)?.parse::<u64>().ok();
        Some(Storage { total_bytes: n(1)? * 1024, free_bytes: n(3)? * 1024 })
    })
}

/// How long a ballast file leaves `target_free` bytes of `free` (measured with no ballast). A
/// partition already at or under the target is refused: there is nothing to fill.
pub fn ballast_size(free: u64, target_free: u64) -> Result<u64, String> {
    match free.checked_sub(target_free) {
        Some(n) if n > 0 => Ok(n),
        _ => Err(format!(
            "{STORAGE} has {} MiB free, already at or under the {} MiB asked for: there is nothing to fill",
            free >> 20,
            target_free >> 20
        )),
    }
}

/// `pidof -s <package>`: the package's process, printing nothing when none runs (exit 1).
pub fn pidof(package: &str) -> Result<Vec<String>, String> {
    check_package(package)?;
    Ok(argv(&["pidof", "-s", package]))
}

/// What `am send-trim-memory` says of a background level asked of a foreground process.
const FOREGROUND_TRIM: &str = "Unable to set a background trim level on a foreground process";

/// Why output a command printed (and exited 0 with) says it failed: its first line that reads as an
/// error (`dumpsys deviceidle force-idle` prints "Unable to go deep idle; not enabled", `am`
/// prints "Error: …" or an exception, `cmd` "Can't find service: …").
pub fn refusal(output: &str) -> Option<String> {
    // An exception's first line hides its cause, which `am` prints below it.
    if output.contains(FOREGROUND_TRIM) {
        return Some(format!(
            "{FOREGROUND_TRIM} (a foreground app takes only running_moderate, running_low and running_critical; send it to the background for the others)"
        ));
    }
    if let Some(cause) = crate::shell_error::cause(output) {
        return Some(cause);
    }
    const STARTS: &[&str] = &[
        "Error",
        "Exception",
        "java.lang.",
        "Unknown",
        "Unable",
        "Can't find service",
        "cmd: Can't find service",
        "No shell command implementation",
        "Bad ",
        "Invalid",
        "Security exception",
        "Failure",
    ];
    output.lines().map(str::trim).find(|l| STARTS.iter().any(|s| l.starts_with(s))).map(str::to_owned)
}

/// Whether output says the service a command addresses isn't on this device (`thermalservice`
/// before API 29): a reset has nothing of it to clear.
pub fn missing_service(output: &str) -> bool {
    output.contains("Can't find service") || output.contains("No shell command implementation")
}

/// What simee set on one app, so `fault_state` names it and a reset puts it back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRecord {
    pub package: String,
    /// Whether simee set its standby bucket.
    #[serde(default)]
    pub bucket_set: bool,
    /// The bucket it was in before (null when that couldn't be read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_before: Option<u32>,
    /// Whether simee made it inactive.
    #[serde(default)]
    pub inactive: bool,
    /// Whether simee disabled it (`pm disable-user`).
    #[serde(default)]
    pub disabled: bool,
    /// Whether simee hid it (`pm hide`).
    #[serde(default)]
    pub hidden: bool,
    /// Whether simee hibernated it.
    #[serde(default)]
    pub hibernated: bool,
    /// The app ops a kill profile set, each with the mode it had.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<OpBefore>,
    /// The runtime permissions a kill profile revoked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked: Vec<String>,
}

/// An app op's mode before a kill profile set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpBefore {
    pub op: String,
    /// Set for the app's uid, not its package.
    pub uid: bool,
    pub mode: String,
}

impl PackageRecord {
    fn any(&self) -> bool {
        self.bucket_set
            || self.inactive
            || self.disabled
            || self.hidden
            || self.hibernated
            || !self.ops.is_empty()
            || !self.revoked.is_empty()
    }
}

/// What a [`Record`] notes per app besides its bucket and inactive flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    Disabled,
    Hidden,
    Hibernated,
}

/// Every app simee changed on a device, kept with the device (`sim-api` writes it beside the AVD).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default)]
    pub packages: Vec<PackageRecord>,
    /// Whether simee made SELinux permissive (it was enforcing before).
    #[serde(default)]
    pub selinux_permissive: bool,
    /// Whether simee remounted `/data` read-only (it was read-write before).
    #[serde(default)]
    pub readonly_data: bool,
    /// Whether simee started a memory holder.
    #[serde(default)]
    pub memory_pressure: bool,
    /// Whether a kill profile put the device on battery.
    #[serde(default)]
    pub unplugged: bool,
    /// Whether a kill profile turned the screen off (it was on before).
    #[serde(default)]
    pub screen_off: bool,
}

impl Record {
    fn entry(&mut self, package: &str) -> &mut PackageRecord {
        let i = match self.packages.iter().position(|p| p.package == package) {
            Some(i) => i,
            None => {
                self.packages.push(PackageRecord { package: package.to_owned(), ..PackageRecord::default() });
                self.packages.len() - 1
            }
        };
        &mut self.packages[i]
    }

    fn prune(&mut self) {
        self.packages.retain(PackageRecord::any);
        self.packages.sort_by(|a, b| a.package.cmp(&b.package));
    }

    /// Whether simee already set this app's bucket: its first bucket is the one to put back.
    pub fn bucket_set(&self, package: &str) -> bool {
        self.packages.iter().any(|p| p.package == package && p.bucket_set)
    }

    /// Notes that simee set an app's bucket, replacing `before`; a later set keeps the first one's.
    pub fn note_bucket(&mut self, package: &str, before: Option<u32>) {
        let e = self.entry(package);
        if !e.bucket_set {
            e.bucket_set = true;
            e.bucket_before = before;
        }
        self.prune();
    }

    /// The bucket to put an app back in, forgetting simee set one.
    pub fn take_bucket(&mut self, package: &str) -> u32 {
        let e = self.entry(package);
        let before = e.bucket_before.take();
        e.bucket_set = false;
        self.prune();
        restore_bucket(before)
    }

    pub fn note_inactive(&mut self, package: &str, on: bool) {
        self.entry(package).inactive = on;
        self.prune();
    }

    /// Notes that simee set (or cleared) one of an app's flags.
    pub fn note_flag(&mut self, package: &str, flag: Flag, on: bool) {
        let e = self.entry(package);
        match flag {
            Flag::Disabled => e.disabled = on,
            Flag::Hidden => e.hidden = on,
            Flag::Hibernated => e.hibernated = on,
        }
        self.prune();
    }

    /// Notes the mode an app op had before simee first set it.
    pub fn note_op(&mut self, package: &str, op: &str, uid: bool, before: &str) {
        let e = self.entry(package);
        if !e.ops.iter().any(|o| o.op == op) {
            e.ops.push(OpBefore { op: op.to_owned(), uid, mode: before.to_owned() });
        }
    }

    pub fn op_before(&self, package: &str, op: &str) -> Option<String> {
        let app = self.packages.iter().find(|p| p.package == package)?;
        app.ops.iter().find(|o| o.op == op).map(|o| o.mode.clone())
    }

    pub fn forget_op(&mut self, package: &str, op: &str) {
        self.entry(package).ops.retain(|o| o.op != op);
        self.prune();
    }

    /// Notes the permissions simee is about to revoke, beside those it did earlier.
    pub fn note_revoked(&mut self, package: &str, permissions: &[String]) {
        let e = self.entry(package);
        for p in permissions {
            if !e.revoked.contains(p) {
                e.revoked.push(p.clone());
            }
        }
        self.prune();
    }

    pub fn revoked(&self, package: &str) -> Vec<String> {
        self.packages.iter().find(|p| p.package == package).map(|p| p.revoked.clone()).unwrap_or_default()
    }

    pub fn forget_revoked(&mut self, package: &str, permission: &str) {
        self.entry(package).revoked.retain(|p| p != permission);
        self.prune();
    }

    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
            && !(self.selinux_permissive || self.readonly_data || self.memory_pressure || self.unplugged || self.screen_off)
    }
}

/// One step of a reset: its command, the app it puts back (`None` for a device-wide one), and
/// whether a device without the service it addresses has nothing to clear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub argv: Argv,
    pub package: Option<String>,
    pub optional_service: bool,
    /// The record flag the step puts back, cleared once it succeeds.
    pub system: Option<System>,
    /// Run as root where the device gives it (`pm unhide`), as the user adb is where not.
    pub root: bool,
}

/// A system-wide change the [`Record`] keeps a flag for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Selinux,
    ReadonlyData,
    MemoryPressure,
    /// The battery unplugged by a kill profile.
    Unplugged,
    ScreenOff,
}

impl System {
    /// Whether putting it back needs root.
    pub fn needs_root(self) -> bool {
        matches!(self, System::Selinux | System::ReadonlyData)
    }
}

impl Record {
    /// Whether simee set one of an app's flags (it wasn't set before).
    pub fn has_flag(&self, package: &str, flag: Flag) -> bool {
        self.packages.iter().any(|p| {
            p.package == package
                && match flag {
                    Flag::Disabled => p.disabled,
                    Flag::Hidden => p.hidden,
                    Flag::Hibernated => p.hibernated,
                }
        })
    }

    /// Forgets that simee made a system-wide change.
    pub fn clear_system(&mut self, system: System) {
        match system {
            System::Selinux => self.selinux_permissive = false,
            System::ReadonlyData => self.readonly_data = false,
            System::MemoryPressure => self.memory_pressure = false,
            System::Unplugged => self.unplugged = false,
            System::ScreenOff => self.screen_off = false,
        }
    }
}

/// Every step of a reset, in order: each device-wide fault off whether or not simee turned it on,
/// each app in the record put back, the ballast removed, and the battery service last.
pub fn reset_plan(record: &Record) -> Vec<Step> {
    let device = |argv: Argv| Step { argv, package: None, optional_service: false, system: None, root: false };
    let sys = |argv: Argv, system| Step { system: Some(system), ..device(argv) };
    let mut steps = vec![
        device(argv(&["dumpsys", "deviceidle", "unforce"])),
        device(argv(&["settings", "put", "global", "low_power", "0"])),
        device(argv(&["cmd", "netpolicy", "set", "restrict-background", "false"])),
        Step { optional_service: true, ..device(argv(&["cmd", "thermalservice", "reset"])) },
        device(argv(&["settings", "put", "global", "always_finish_activities", "0"])),
    ];
    // First: every other step writes to /data (the apps' settings, the ballast's removal).
    if record.readonly_data {
        steps.insert(0, sys(argv(&["mount", "-o", "remount,rw", STORAGE]), System::ReadonlyData));
    }
    for p in record.packages.iter().filter(|p| package_ok(&p.package)) {
        let app = |argv: Argv| Step { package: Some(p.package.clone()), ..device(argv) };
        if p.inactive {
            steps.push(app(argv(&["am", "set-inactive", &p.package, "false"])));
        }
        if p.hibernated {
            steps.push(app(argv(&["cmd", "app_hibernation", "set-state", "--user", "0", &p.package, "false"])));
        }
        if p.hidden {
            steps.push(Step { root: true, ..app(argv(&["pm", "unhide", "--user", "0", &p.package])) });
        }
        if p.disabled {
            steps.push(app(argv(&["pm", "enable", "--user", "0", &p.package])));
        }
        if p.bucket_set {
            let back = restore_bucket(p.bucket_before);
            let named = BUCKETS.iter().find(|(_, b)| *b == back).map_or("active", |(n, _)| n);
            steps.push(app(argv(&["am", "set-standby-bucket", &p.package, named])));
        }
        for o in &p.ops {
            steps.push(app(crate::kill_profile::app_op(&p.package, &o.op, &o.mode, o.uid)));
        }
        for permission in &p.revoked {
            steps.push(app(argv(&["pm", "grant", &p.package, permission])));
        }
    }
    steps.push(device(remove_ballast()));
    // Only what simee changed: setenforce and remount need root, so a device simee never touched
    // that way must not fail the reset.
    if record.selinux_permissive {
        steps.push(sys(argv(&["setenforce", "1"]), System::Selinux));
    }
    if record.memory_pressure {
        steps.push(sys(memory_stop(), System::MemoryPressure));
    }
    if record.screen_off {
        steps.push(sys(argv(&["input", "keyevent", "KEYCODE_WAKEUP"]), System::ScreenOff));
    }
    steps.push(sys(argv(&["dumpsys", "battery", "reset"]), System::Unplugged));
    steps
}

/// The marker before each section of [`state_script`]'s output.
const MARK: &str = "@simee:";

/// One shell script that prints everything `fault_state` reads, each part after a marker line: the
/// device idle controller's force flag and state, battery saver, data saver, the thermal override,
/// always-finish, `/data`'s space and the ballast, and the bucket and inactive flag of each app in
/// the record. Every command's errors land in its section; a section that reads as nothing known
/// is null in the state.
pub fn state_script(record: &Record) -> String {
    let mut s = format!(
        "echo {MARK}doze; dumpsys deviceidle 2>&1 | grep -E '^ *(mForceIdle|mState)='; \
         echo {MARK}low_power; settings get global low_power 2>&1; \
         echo {MARK}restrict; cmd netpolicy get restrict-background 2>&1; \
         echo {MARK}thermal; dumpsys thermalservice 2>&1 | grep -E 'IsStatusOverride|Thermal Status'; \
         echo {MARK}finish; settings get global always_finish_activities 2>&1; \
         echo {MARK}df; df -Pk {STORAGE} 2>&1; \
         echo {MARK}ballast; stat -c %s {BALLAST} 2>/dev/null; \
         echo {MARK}selinux; getenforce 2>&1; \
         echo {MARK}mounts; grep ' {STORAGE} ' /proc/mounts 2>&1; \
         echo {MARK}memory; read p m < {MEMORY_FILE} 2>/dev/null && kill -0 $p 2>/dev/null && echo $m"
    );
    for p in record.packages.iter().filter(|p| package_ok(&p.package)) {
        let name = &p.package;
        s.push_str(&format!(
            "; echo {MARK}bucket:{name}; am get-standby-bucket {name} 2>&1; echo {MARK}inactive:{name}; am get-inactive {name} 2>&1; \
             echo {MARK}pm:{name}; dumpsys package {name} 2>&1 | grep -m1 'User 0:'; \
             echo {MARK}hibernation:{name}; cmd app_hibernation get-state --user 0 {name} 2>&1"
        ));
    }
    s
}

/// One app's standby state, for an app in the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PackageState {
    pub package: String,
    /// Its bucket now, by name ([`bucket_name`]).
    pub bucket: Option<String>,
    /// The bucket simee replaced, when simee set one; a reset puts it back.
    pub bucket_before: Option<String>,
    /// Whether simee set its bucket.
    pub bucket_set: bool,
    pub inactive: Option<bool>,
    /// Disabled by `pm disable-user`, hidden by `pm hide` and hibernated, as the device reports.
    pub disabled: Option<bool>,
    pub hidden: Option<bool>,
    pub hibernated: Option<bool>,
    /// The app ops and runtime permissions a kill profile took, as a reset gives them back.
    pub ops_before: Vec<OpBefore>,
    pub revoked: Vec<String>,
}

/// What `fault_state` reads: each value as the device reports it, null where the device couldn't
/// say (a service missing on its API level).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct State {
    /// Kinds active now, in [`Kind::ALL`]'s order.
    pub active: Vec<&'static str>,
    /// Whether deep idle is forced (`mForceIdle`).
    pub doze: Option<bool>,
    /// The deep idle state (`ACTIVE`, `IDLE`, …).
    pub idle_state: Option<String>,
    /// The light idle state, by the same names.
    pub light_idle_state: Option<String>,
    pub battery_saver: Option<bool>,
    pub data_saver: Option<bool>,
    pub thermal_override: Option<bool>,
    /// The thermal status by name ([`THERMAL`]).
    pub thermal_status: Option<String>,
    pub always_finish_activities: Option<bool>,
    pub storage: Option<Storage>,
    /// The ballast file's size, null when there is none.
    pub ballast_bytes: Option<u64>,
    /// SELinux's mode: `enforcing`, `permissive` or `disabled`.
    pub selinux: Option<String>,
    /// Whether `/data` is mounted read-only.
    pub data_readonly: Option<bool>,
    /// The MiB a running `memory_pressure` holder holds, null without one.
    pub memory_pressure_mb: Option<u32>,
    pub packages: Vec<PackageState>,
}

fn sections(text: &str) -> Vec<(&str, String)> {
    let mut out: Vec<(&str, String)> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.trim().strip_prefix(MARK) {
            out.push((name, String::new()));
        } else if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

fn flag(body: &str) -> Option<bool> {
    match body.trim() {
        "1" => Some(true),
        // `null`: never set, which is off.
        "0" | "null" => Some(false),
        _ => None,
    }
}

fn after<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.lines().find_map(|l| l.trim().strip_prefix(key)).map(str::trim)
}

/// (disabled, hidden) from `dumpsys package`'s `User 0:` line (`hidden=false … enabled=3`): the
/// component enabled states 2 (disabled), 3 (disabled by the user) and 4 (until used) count as
/// disabled.
fn parse_user_state(body: &str) -> (Option<bool>, Option<bool>) {
    let Some(line) = body.lines().find(|l| l.contains("User 0:")) else { return (None, None) };
    let field = |key: &str| line.split_whitespace().find_map(|w| w.strip_prefix(key));
    let hidden = field("hidden=").and_then(|v| v.parse().ok());
    let disabled = field("enabled=").and_then(|v| v.parse::<u32>().ok()).map(|n| matches!(n, 2..=4));
    (disabled, hidden)
}

/// [`state_script`]'s output read, for the apps in `record`.
pub fn parse_state(text: &str, record: &Record) -> State {
    let mut st = State::default();
    let parts = sections(text);
    let get = |name: &str| parts.iter().find(|(n, _)| *n == name).map(|(_, b)| b.as_str());
    if let Some(b) = get("doze") {
        st.doze = after(b, "mForceIdle=").and_then(|v| v.parse().ok());
        st.idle_state = after(b, "mState=").and_then(|v| v.split_whitespace().next()).map(str::to_owned);
        // On `mState`'s own line.
        st.light_idle_state = b.split_once("mLightState=").and_then(|(_, v)| v.split_whitespace().next()).map(str::to_owned);
    }
    st.battery_saver = get("low_power").and_then(flag);
    st.data_saver = get("restrict").and_then(|b| {
        let v = after(b, "Restrict background status:")?;
        match v {
            "enabled" => Some(true),
            "disabled" => Some(false),
            _ => None,
        }
    });
    if let Some(b) = get("thermal") {
        st.thermal_override = after(b, "IsStatusOverride:").and_then(|v| v.parse().ok());
        st.thermal_status = after(b, "Thermal Status:")
            .and_then(|v| v.parse::<usize>().ok())
            .map(|n| THERMAL.get(n).map_or_else(|| n.to_string(), |s| (*s).to_owned()));
    }
    st.always_finish_activities = get("finish").and_then(flag);
    st.storage = get("df").and_then(parse_df);
    st.ballast_bytes = get("ballast").and_then(|b| b.trim().parse().ok());
    st.selinux = get("selinux").and_then(parse_selinux);
    st.data_readonly = get("mounts").and_then(parse_data_readonly);
    st.memory_pressure_mb = get("memory").and_then(|b| b.trim().parse().ok());
    for p in &record.packages {
        let (disabled, hidden) = get(&format!("pm:{}", p.package)).map_or((None, None), parse_user_state);
        let hibernated = get(&format!("hibernation:{}", p.package)).and_then(|b| match b.trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        });
        let bucket =
            get(&format!("bucket:{}", p.package)).and_then(|b| b.lines().find_map(|l| l.trim().parse::<u32>().ok())).map(bucket_name);
        let inactive = get(&format!("inactive:{}", p.package)).and_then(|b| after(b, "Idle=")).and_then(|v| v.parse().ok());
        st.packages.push(PackageState {
            package: p.package.clone(),
            bucket,
            bucket_before: p.bucket_set.then(|| p.bucket_before.map(bucket_name)).flatten(),
            bucket_set: p.bucket_set,
            inactive,
            disabled,
            hidden,
            hibernated,
            ops_before: p.ops.clone(),
            revoked: p.revoked.clone(),
        });
    }
    st.active = Kind::ALL
        .into_iter()
        .filter(|k| match k {
            Kind::Doze => st.doze == Some(true),
            Kind::StandbyBucket => st.packages.iter().any(|p| p.bucket_set),
            Kind::Inactive => st.packages.iter().any(|p| p.inactive == Some(true)),
            Kind::BatterySaver => st.battery_saver == Some(true),
            Kind::DataSaver => st.data_saver == Some(true),
            Kind::Thermal => st.thermal_override == Some(true),
            Kind::AlwaysFinishActivities => st.always_finish_activities == Some(true),
            Kind::StorageFill => st.ballast_bytes.is_some(),
            Kind::PackageDisable => st.packages.iter().any(|p| p.disabled == Some(true)),
            Kind::PackageHide => st.packages.iter().any(|p| p.hidden == Some(true)),
            Kind::Hibernate => st.packages.iter().any(|p| p.hibernated == Some(true)),
            Kind::SelinuxPermissive => st.selinux.as_deref() == Some("permissive"),
            Kind::ReadonlyData => st.data_readonly == Some(true),
            Kind::MemoryPressure => st.memory_pressure_mb.is_some(),
            Kind::TrimMemory | Kind::Kill | Kind::KillProfile | Kind::Reset => false,
        })
        .map(Kind::name)
        .collect();
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(cmds: &[Argv]) -> Vec<String> {
        cmds.iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn kinds_parse_by_name_and_say_what_they_take() {
        for k in Kind::ALL {
            assert_eq!(Kind::parse(k.name()), Ok(k));
            assert!(k.params().iter().all(|p| PARAMS.contains(p)), "{k:?}");
        }
        let e = Kind::parse("sleep").expect_err("unknown");
        assert!(e.starts_with("unknown fault kind `sleep` (doze, standby_bucket,"), "{e}");
        assert!(Kind::Doze.lasting() && Kind::StorageFill.lasting());
        assert!(!Kind::Kill.lasting() && !Kind::TrimMemory.lasting() && !Kind::Reset.lasting());
    }

    #[test]
    fn each_fault_is_its_shell_commands() {
        let cases: Vec<(Fault, Vec<&str>)> = vec![
            (Fault::Doze(true), vec!["dumpsys battery unplug", "dumpsys deviceidle force-idle deep"]),
            (Fault::Doze(false), vec!["dumpsys deviceidle unforce"]),
            (Fault::LightDoze, vec!["dumpsys battery unplug", "dumpsys deviceidle unforce", "dumpsys deviceidle force-idle light"]),
            (Fault::StandbyBucket { package: "com.example.app".into(), bucket: 40 }, vec!["am set-standby-bucket com.example.app rare"]),
            (Fault::StandbyBucket { package: "com.example.app".into(), bucket: 5 }, vec!["am set-standby-bucket com.example.app 5"]),
            (
                Fault::Inactive { package: "com.example.app".into(), on: true },
                vec!["dumpsys battery unplug", "am set-inactive com.example.app true"],
            ),
            (Fault::Inactive { package: "com.example.app".into(), on: false }, vec!["am set-inactive com.example.app false"]),
            (Fault::BatterySaver(true), vec!["dumpsys battery unplug", "settings put global low_power 1"]),
            (Fault::BatterySaver(false), vec!["settings put global low_power 0"]),
            (Fault::DataSaver(true), vec!["cmd netpolicy set restrict-background true"]),
            (Fault::DataSaver(false), vec!["cmd netpolicy set restrict-background false"]),
            (Fault::Thermal(Some(3)), vec!["cmd thermalservice override-status 3"]),
            (Fault::Thermal(None), vec!["cmd thermalservice reset"]),
            (Fault::AlwaysFinishActivities(true), vec!["settings put global always_finish_activities 1"]),
            (Fault::AlwaysFinishActivities(false), vec!["settings put global always_finish_activities 0"]),
            (
                Fault::TrimMemory { target: Target::Package("com.example.app:remote".into()), level: "COMPLETE" },
                vec!["am send-trim-memory com.example.app:remote COMPLETE"],
            ),
            (Fault::TrimMemory { target: Target::Pid(4321), level: "RUNNING_LOW" }, vec!["am send-trim-memory 4321 RUNNING_LOW"]),
            (Fault::Kill { package: "com.example.app".into() }, vec!["am kill com.example.app"]),
            (Fault::Fill { bytes: 1 << 30 }, vec!["fallocate -l 1073741824 /data/local/tmp/simee-ballast"]),
            (Fault::Unfill, vec!["rm -f /data/local/tmp/simee-ballast"]),
        ];
        for (fault, want) in cases {
            assert_eq!(words(&fault.commands().expect("commands")), want, "{fault:?}");
        }
        // A package name never carries shell words.
        for bad in ["com.example; reboot", "", "1com.x", "com..x", "com.x y"] {
            let e = Fault::Kill { package: bad.into() }.commands().expect_err(bad);
            assert!(e.contains("isn't an Android package name"), "{e}");
        }
        assert!(Fault::TrimMemory { target: Target::Package("a;b:remote".into()), level: "COMPLETE" }.commands().is_err());
    }

    #[test]
    fn buckets_statuses_and_levels_parse() {
        assert_eq!(bucket("rare"), Ok(40));
        assert_eq!(bucket("restricted"), Ok(45));
        assert!(bucket("never").expect_err("never").contains("active, working_set, frequent, rare, restricted"));
        assert_eq!(
            (bucket_name(10), bucket_name(5), bucket_name(50), bucket_name(33)),
            ("active".into(), "exempted".into(), "never".into(), "33".into())
        );
        assert_eq!((restore_bucket(Some(30)), restore_bucket(Some(5)), restore_bucket(None)), (30, 10, 10));
        assert_eq!((thermal_status("severe"), thermal_status("6"), thermal_status("none")), (Ok(3), Ok(6), Ok(0)));
        assert!(thermal_status("7").is_err() && thermal_status("hot").is_err());
        assert_eq!((trim_level("complete"), trim_level("running-critical")), (Ok("COMPLETE"), Ok("RUNNING_CRITICAL")));
        assert!(trim_level("low").expect_err("low").contains("running_low"));
    }

    #[test]
    fn storage_fill_is_sized_from_df() {
        let df = "Filesystem     1K-blocks    Used Available Use% Mounted on\n/dev/block/dm-5   6082144 1503232   4562528  25% /data\n";
        let s = parse_df(df).expect("df");
        assert_eq!(s, Storage { total_bytes: 6_082_144 * 1024, free_bytes: 4_562_528 * 1024 });
        assert_eq!(parse_df("df: /data: Permission denied\n"), None);
        assert_eq!(ballast_size(4 << 30, 1 << 30), Ok(3 << 30));
        let e = ballast_size(500 << 20, 1 << 30).expect_err("under");
        assert_eq!(e, "/data has 500 MiB free, already at or under the 1024 MiB asked for: there is nothing to fill");
        assert!(ballast_size(1 << 30, 1 << 30).is_err());
    }

    #[test]
    fn refusals_read_from_output_that_exited_zero() {
        assert_eq!(refusal("Unable to go deep idle; not enabled\n").as_deref(), Some("Unable to go deep idle; not enabled"));
        assert_eq!(refusal("Now forced in to deep idle mode\n"), None);
        assert_eq!(refusal("cmd: Can't find service: thermalservice\n").as_deref(), Some("cmd: Can't find service: thermalservice"));
        assert_eq!(refusal("Exception occurred while executing 'set-standby-bucket':\njava.lang.IllegalArgumentException: Cannot set the standby bucket\n").as_deref(), Some("java.lang.IllegalArgumentException: Cannot set the standby bucket"));
        let trim = "Exception occurred while executing 'send-trim-memory':\njava.lang.IllegalArgumentException: Unable to set a background trim level on a foreground process\n";
        assert!(refusal(trim).expect("cause").starts_with("Unable to set a background trim level"));
        assert_eq!(refusal(""), None);
        assert!(missing_service("cmd: Can't find service: thermalservice"));
        assert!(!missing_service("Error: bad status"));
    }

    #[test]
    fn the_record_keeps_the_first_bucket_and_drops_what_was_put_back() {
        let mut r = Record::default();
        r.note_bucket("com.b", Some(10));
        r.note_bucket("com.b", Some(40));
        r.note_inactive("com.a", true);
        assert!(r.bucket_set("com.b") && !r.bucket_set("com.a"));
        assert_eq!(r.packages.iter().map(|p| p.package.as_str()).collect::<Vec<_>>(), ["com.a", "com.b"]);
        assert_eq!(r.packages[1].bucket_before, Some(10));
        let text = serde_json::to_string(&r).expect("json");
        assert_eq!(serde_json::from_str::<Record>(&text).expect("back"), r);
        assert_eq!(r.take_bucket("com.b"), 10);
        r.note_inactive("com.a", false);
        assert!(r.is_empty());
        // A record written by an older simee, with fields missing, still reads.
        assert_eq!(serde_json::from_str::<Record>("{}").expect("empty"), Record::default());
    }

    #[test]
    fn a_reset_turns_everything_off_and_puts_each_app_back() {
        let mut r = Record::default();
        r.note_bucket("com.example.app", Some(30));
        r.note_inactive("com.example.app", true);
        r.note_bucket("com.other", None);
        let plan = reset_plan(&r);
        let lines: Vec<String> = plan.iter().map(|s| s.argv.join(" ")).collect();
        assert_eq!(
            lines,
            [
                "dumpsys deviceidle unforce",
                "settings put global low_power 0",
                "cmd netpolicy set restrict-background false",
                "cmd thermalservice reset",
                "settings put global always_finish_activities 0",
                "am set-inactive com.example.app false",
                "am set-standby-bucket com.example.app frequent",
                "am set-standby-bucket com.other active",
                "rm -f /data/local/tmp/simee-ballast",
                "dumpsys battery reset",
            ]
        );
        assert!(plan[3].optional_service && plan.iter().filter(|s| s.optional_service).count() == 1);
        assert_eq!(plan[6].package.as_deref(), Some("com.example.app"));
        assert_eq!(reset_plan(&Record::default()).len(), 7);
    }

    /// What an API 34 guest prints for [`state_script`] with a fault of every kind on.
    const ALL_ON: &str = "@simee:doze
  mForceIdle=true
  mState=IDLE mLightState=OVERRIDE
@simee:low_power
1
@simee:restrict
Restrict background status: enabled
@simee:thermal
IsStatusOverride: true
Thermal Status: 3
@simee:finish
1
@simee:df
Filesystem     1K-blocks    Used Available Use% Mounted on
/dev/block/dm-5   6082144 5034592   1047552  83% /data
@simee:ballast
3221225472
@simee:bucket:com.example.app
40
@simee:inactive:com.example.app
Idle=true
";

    #[test]
    fn the_state_reads_every_fault() {
        let mut r = Record::default();
        r.note_bucket("com.example.app", Some(10));
        r.note_inactive("com.example.app", true);
        let script = state_script(&r);
        assert!(
            script.contains(
                "am get-standby-bucket com.example.app 2>&1; echo @simee:inactive:com.example.app; am get-inactive com.example.app"
            )
        );
        assert!(script.contains("stat -c %s /data/local/tmp/simee-ballast") && script.contains("df -Pk /data"));
        let st = parse_state(ALL_ON, &r);
        assert_eq!(
            st.active,
            ["doze", "standby_bucket", "inactive", "battery_saver", "data_saver", "thermal", "always_finish_activities", "storage_fill"]
        );
        assert_eq!((st.doze, st.idle_state.as_deref()), (Some(true), Some("IDLE")));
        assert_eq!((st.thermal_override, st.thermal_status.as_deref()), (Some(true), Some("severe")));
        assert_eq!(st.storage.map(|s| s.free_bytes), Some(1_047_552 * 1024));
        assert_eq!(st.ballast_bytes, Some(3 << 30));
        assert_eq!(
            st.packages,
            [PackageState {
                package: "com.example.app".into(),
                bucket: Some("rare".into()),
                bucket_before: Some("active".into()),
                bucket_set: true,
                inactive: Some(true),
                disabled: None,
                hidden: None,
                hibernated: None,
                ops_before: Vec::new(),
                revoked: Vec::new(),
            }]
        );
        assert_eq!(replug(&st, &Record::default()), None);
    }

    #[test]
    fn the_state_of_a_quiet_device_and_one_missing_services() {
        let quiet = "@simee:doze\n  mForceIdle=false\n  mState=ACTIVE mLightState=ACTIVE\n@simee:low_power\nnull\n@simee:restrict\nRestrict background status: disabled\n\
                     @simee:thermal\nIsStatusOverride: false\nThermal Status: 0\n@simee:finish\nnull\n@simee:df\n/dev/block/dm-5 100 50 50 50% /data\n@simee:ballast\n";
        let st = parse_state(quiet, &Record::default());
        assert!(st.active.is_empty(), "{:?}", st.active);
        assert_eq!(
            (st.doze, st.battery_saver, st.data_saver, st.always_finish_activities),
            (Some(false), Some(false), Some(false), Some(false))
        );
        assert_eq!((st.thermal_status.as_deref(), st.ballast_bytes), (Some("none"), None));
        assert_eq!(replug(&st, &Record::default()).map(|a| a.join(" ")).as_deref(), Some("dumpsys battery reset"));
        let mut idle = Record::default();
        idle.note_inactive("com.example.app", true);
        assert_eq!(replug(&st, &idle), None, "an app is idle only on battery");
        // API 28: no thermal service, and nothing else printed.
        let old = "@simee:doze\n@simee:thermal\n@simee:low_power\n0\n";
        let st = parse_state(old, &Record::default());
        assert_eq!((st.doze, st.thermal_override, st.thermal_status, st.storage), (None, None, None, None));
        assert_eq!(st.battery_saver, Some(false));
        // Battery saver alone still needs the device on battery.
        let saver = parse_state("@simee:low_power\n1\n", &Record::default());
        assert_eq!(replug(&saver, &Record::default()), None);
    }

    #[test]
    fn the_package_and_system_faults_are_their_shell_commands() {
        let cases: Vec<(Fault, Vec<&str>)> = vec![
            (Fault::PackageDisable { package: "com.example.app".into(), on: true }, vec!["pm disable-user --user 0 com.example.app"]),
            (Fault::PackageDisable { package: "com.example.app".into(), on: false }, vec!["pm enable --user 0 com.example.app"]),
            (Fault::PackageHide { package: "com.example.app".into(), on: true }, vec!["pm hide --user 0 com.example.app"]),
            (Fault::PackageHide { package: "com.example.app".into(), on: false }, vec!["pm unhide --user 0 com.example.app"]),
            (
                Fault::Hibernate { package: "com.example.app".into(), on: true },
                vec!["cmd app_hibernation set-state --user 0 com.example.app true"],
            ),
            (Fault::SelinuxPermissive(true), vec!["setenforce 0"]),
            (Fault::SelinuxPermissive(false), vec!["setenforce 1"]),
            (Fault::ReadonlyData(true), vec!["mount -o remount,ro /data"]),
            (Fault::ReadonlyData(false), vec!["mount -o remount,rw /data"]),
        ];
        for (fault, want) in cases {
            assert_eq!(words(&fault.commands().expect("commands")), want, "{fault:?}");
        }
        for f in [
            Fault::PackageDisable { package: "a;b".into(), on: true },
            Fault::PackageHide { package: "a b".into(), on: true },
            Fault::Hibernate { package: "".into(), on: true },
        ] {
            assert!(f.commands().expect_err("bad").contains("isn't an Android package name"), "{f:?}");
        }
    }

    #[test]
    fn memory_pressure_holds_the_asked_mib_and_is_bounded() {
        let start = memory_start(512).expect("start");
        assert_eq!(&start[..2], ["sh", "-c"]);
        // 512 MiB held as base64 is 384 MiB of random bytes.
        assert!(start[2].contains("head -c 402653184 /dev/urandom | base64"), "{}", start[2]);
        assert!(start[2].contains("echo READY > /data/local/tmp/simee-memory-pressure.log"));
        assert!(start[2].contains("sleep 3600") && start[2].contains("echo \"$p 512\" > /data/local/tmp/simee-memory-pressure"));
        // The holder lets go of adb's streams itself: after the `)` mksh would keep copies of them.
        assert!(start[2].contains("( exec </dev/null >/dev/null 2>&1; ") && start[2].contains(" ) & p=$!"), "{}", start[2]);
        // A holder whose pid can't be written (a read-only /data) is stopped, not left running.
        assert!(start[2].contains("then kill $p;") && start[2].contains("exit 1"));
        assert!(memory_start(0).is_err() && memory_start(8193).is_err() && memory_start(8192).is_ok());
        assert!(memory_stop()[2].contains("kill $p"));
        assert!(memory_ready("READY\n") && !memory_ready("") && !memory_ready("cat: no such file"));
        let all = Fault::MemoryPressure { mb: 64 }.commands().expect("cmds");
        assert_eq!(all.len(), 2, "an earlier holder is stopped first");
    }

    #[test]
    fn selinux_and_mount_output_read() {
        assert_eq!(parse_selinux("Permissive\n").as_deref(), Some("permissive"));
        assert_eq!(parse_selinux("Enforcing").as_deref(), Some("enforcing"));
        assert_eq!(parse_selinux("getenforce: not found"), None);
        let rw = "/dev/block/dm-5 /data ext4 rw,seclabel,nosuid,nodev,noatime 0 0\n";
        let ro = "/dev/block/dm-5 /data ext4 ro,seclabel,nosuid,nodev,noatime 0 0\n";
        assert_eq!((parse_data_readonly(rw), parse_data_readonly(ro), parse_data_readonly("")), (Some(false), Some(true), None));
        // `errors=remount-ro` isn't read-only.
        assert_eq!(parse_data_readonly("/dev/x /data ext4 rw,errors=remount-ro 0 0"), Some(false));
    }

    #[test]
    fn a_reset_puts_back_what_a_kill_profile_took() {
        let mut r = Record { unplugged: true, screen_off: true, ..Record::default() };
        r.note_op("a.b", "WAKE_LOCK", false, "allow");
        r.note_op("a.b", "WAKE_LOCK", false, "ignore");
        r.note_op("a.b", "SCHEDULE_EXACT_ALARM", true, "default");
        r.note_revoked("a.b", &["android.permission.CAMERA".into()]);
        assert_eq!(r.op_before("a.b", "WAKE_LOCK").as_deref(), Some("allow"), "the first one's");
        let lines: Vec<String> = reset_plan(&r).iter().map(|s| s.argv.join(" ")).collect();
        for want in [
            "appops set a.b WAKE_LOCK allow",
            "appops set --uid a.b SCHEDULE_EXACT_ALARM default",
            "pm grant a.b android.permission.CAMERA",
            "input keyevent KEYCODE_WAKEUP",
        ] {
            assert!(lines.iter().any(|l| l == want), "{want} in {lines:?}");
        }
        let plugged = State::default();
        assert_eq!(replug(&plugged, &r), None, "the profile still needs it unplugged");
        r.clear_system(System::Unplugged);
        assert!(replug(&plugged, &r).is_some());
        r.clear_system(System::ScreenOff);
        r.forget_op("a.b", "WAKE_LOCK");
        r.forget_op("a.b", "SCHEDULE_EXACT_ALARM");
        assert!(!r.is_empty());
        r.forget_revoked("a.b", "android.permission.CAMERA");
        assert!(r.is_empty());
    }

    #[test]
    fn a_reset_puts_back_only_what_simee_changed_on_apps_and_the_system() {
        let mut r = Record::default();
        r.note_flag("com.example.app", Flag::Disabled, true);
        r.note_flag("com.example.app", Flag::Hidden, true);
        r.note_flag("com.example.app", Flag::Hibernated, true);
        r.selinux_permissive = true;
        r.readonly_data = true;
        r.memory_pressure = true;
        let lines: Vec<String> = reset_plan(&r).iter().map(|s| s.argv.join(" ")).collect();
        for want in [
            "cmd app_hibernation set-state --user 0 com.example.app false",
            "pm unhide --user 0 com.example.app",
            "pm enable --user 0 com.example.app",
            "mount -o remount,rw /data",
            "setenforce 1",
        ] {
            assert!(lines.iter().any(|l| l == want), "{want} in {lines:?}");
        }
        assert!(lines.iter().any(|l| l.starts_with("sh -c read p m < /data/local/tmp/simee-memory-pressure")));
        assert_eq!(lines.last().map(String::as_str), Some("dumpsys battery reset"));
        // /data is writable again before anything writes to it.
        assert_eq!(lines[0], "mount -o remount,rw /data");
        // Putting each flag back drops the record; one simee never set adds no step.
        r.note_flag("com.example.app", Flag::Disabled, false);
        r.note_flag("com.example.app", Flag::Hidden, false);
        r.note_flag("com.example.app", Flag::Hibernated, false);
        assert!(!r.is_empty());
        (r.selinux_permissive, r.readonly_data, r.memory_pressure) = (false, false, false);
        assert!(r.is_empty());
        let json = serde_json::to_string(&r).expect("json");
        assert_eq!(serde_json::from_str::<Record>(&json).expect("back"), r);
    }

    #[test]
    fn the_state_reads_the_new_kinds() {
        let mut r = Record::default();
        r.note_flag("com.example.app", Flag::Disabled, true);
        r.note_flag("com.example.app", Flag::Hidden, true);
        r.note_flag("com.example.app", Flag::Hibernated, true);
        let script = state_script(&r);
        for want in [
            "getenforce",
            "grep ' /data ' /proc/mounts",
            "dumpsys package com.example.app",
            "cmd app_hibernation get-state --user 0 com.example.app",
        ] {
            assert!(script.contains(want), "{want}");
        }
        let text = "@simee:selinux\nPermissive\n@simee:mounts\n/dev/block/dm-5 /data ext4 ro,seclabel 0 0\n@simee:memory\n512\n\
                    @simee:pm:com.example.app\n    User 0: ceDataInode=1 installed=true hidden=true suspended=false stopped=false notLaunched=false enabled=3 instant=false\n\
                    @simee:hibernation:com.example.app\ntrue\n";
        let st = parse_state(text, &r);
        assert_eq!((st.selinux.as_deref(), st.data_readonly, st.memory_pressure_mb), (Some("permissive"), Some(true), Some(512)));
        let p = &st.packages[0];
        assert_eq!((p.disabled, p.hidden, p.hibernated), (Some(true), Some(true), Some(true)));
        assert_eq!(st.active, ["package_disable", "package_hide", "selinux_permissive", "readonly_data", "memory_pressure", "hibernate"]);
        // Nothing readable (API 28: no app_hibernation; no memory holder) is null.
        let st = parse_state("@simee:memory\n@simee:hibernation:com.example.app\ncmd: Can't find service: app_hibernation\n", &r);
        assert_eq!((st.memory_pressure_mb, st.packages[0].hibernated, st.selinux), (None, None, None));
        // enabled=0 and hidden=false: neither.
        let ok = "@simee:pm:com.example.app\n    User 0: installed=true hidden=false enabled=0\n";
        let p = &parse_state(ok, &r).packages[0].clone();
        assert_eq!((p.disabled, p.hidden), (Some(false), Some(false)));
    }
}
