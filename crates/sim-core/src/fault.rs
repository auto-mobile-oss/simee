//! Android fault injection (#165): the conditions `fault` puts a device in and takes it out of,
//! as the adb shell commands that do it, and `fault_state`'s reading of what is active. No I/O:
//! `sim-api`'s `android_fault.rs` runs the commands over adb.
//!
//! - Doze and app standby: `dumpsys deviceidle force-idle deep` / `unforce`,
//!   `am set-standby-bucket <package> <bucket>`, `am set-inactive <package> true|false`.
//! - Battery saver, data saver and thermal: `settings put global low_power 1|0`,
//!   `cmd netpolicy set restrict-background true|false`, `cmd thermalservice override-status <n>`
//!   / `reset`.
//! - Lifecycle stress: `settings put global always_finish_activities 1|0`,
//!   `am send-trim-memory <process> <level>`, `am kill <package>`.
//! - Storage: a ballast file on `/data` ([`BALLAST`]) sized from `df` to leave a target free.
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
    Reset,
}

impl Kind {
    pub const ALL: [Kind; 11] = [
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
            Kind::Doze | Kind::BatterySaver | Kind::DataSaver | Kind::AlwaysFinishActivities => &["on"],
            Kind::StandbyBucket => &["on", "bundle_id", "bucket"],
            Kind::Inactive => &["on", "bundle_id"],
            Kind::Thermal => &["on", "status"],
            Kind::TrimMemory => &["bundle_id", "pid", "trim_level"],
            Kind::Kill => &["bundle_id"],
            Kind::StorageFill => &["on", "free_mib"],
            Kind::Reset => &[],
        }
    }
}

/// Every parameter some kind reads, for [`Kind::params`]' check.
pub const PARAMS: &[&str] = &["on", "bundle_id", "pid", "bucket", "status", "trim_level", "free_mib"];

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
}

impl Fault {
    /// The commands that apply it, in order. A package name that isn't one is refused here.
    pub fn commands(&self) -> Result<Vec<Argv>, String> {
        let on = |b: bool| if b { "1" } else { "0" };
        Ok(match self {
            Fault::Doze(true) => vec![argv(&["dumpsys", "battery", "unplug"]), argv(&["dumpsys", "deviceidle", "force-idle", "deep"])],
            Fault::Doze(false) => vec![argv(&["dumpsys", "deviceidle", "unforce"])],
            Fault::StandbyBucket { package, bucket } => {
                check_package(package)?;
                let named = BUCKETS.iter().find(|(_, b)| b == bucket).map_or_else(|| bucket.to_string(), |(n, _)| (*n).to_owned());
                vec![argv(&["am", "set-standby-bucket", package, &named])]
            }
            Fault::Inactive { package, on } => {
                check_package(package)?;
                vec![argv(&["am", "set-inactive", package, if *on { "true" } else { "false" }])]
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
        })
    }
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

/// `dumpsys battery reset`, once neither doze nor battery saver needs the device on battery.
pub fn replug(state: &State) -> Option<Argv> {
    (state.doze != Some(true) && state.battery_saver != Some(true)).then(|| argv(&["dumpsys", "battery", "reset"]))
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
}

/// Every app simee changed on a device, kept with the device (`sim-api` writes it beside the AVD).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default)]
    pub packages: Vec<PackageRecord>,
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
        self.packages.retain(|p| p.bucket_set || p.inactive);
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

    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }
}

/// One step of a reset: its command, the app it puts back (`None` for a device-wide one), and
/// whether a device without the service it addresses has nothing to clear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub argv: Argv,
    pub package: Option<String>,
    pub optional_service: bool,
}

/// Every step of a reset, in order: each device-wide fault off whether or not simee turned it on,
/// each app in the record put back, the ballast removed, and the battery service last.
pub fn reset_plan(record: &Record) -> Vec<Step> {
    let device = |argv: Argv| Step { argv, package: None, optional_service: false };
    let mut steps = vec![
        device(argv(&["dumpsys", "deviceidle", "unforce"])),
        device(argv(&["settings", "put", "global", "low_power", "0"])),
        device(argv(&["cmd", "netpolicy", "set", "restrict-background", "false"])),
        Step { argv: argv(&["cmd", "thermalservice", "reset"]), package: None, optional_service: true },
        device(argv(&["settings", "put", "global", "always_finish_activities", "0"])),
    ];
    for p in record.packages.iter().filter(|p| package_ok(&p.package)) {
        let app = |argv: Argv| Step { argv, package: Some(p.package.clone()), optional_service: false };
        if p.inactive {
            steps.push(app(argv(&["am", "set-inactive", &p.package, "false"])));
        }
        if p.bucket_set {
            let back = restore_bucket(p.bucket_before);
            let named = BUCKETS.iter().find(|(_, b)| *b == back).map_or("active", |(n, _)| n);
            steps.push(app(argv(&["am", "set-standby-bucket", &p.package, named])));
        }
    }
    steps.push(device(remove_ballast()));
    steps.push(device(argv(&["dumpsys", "battery", "reset"])));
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
         echo {MARK}ballast; stat -c %s {BALLAST} 2>/dev/null"
    );
    for p in record.packages.iter().filter(|p| package_ok(&p.package)) {
        let name = &p.package;
        s.push_str(&format!(
            "; echo {MARK}bucket:{name}; am get-standby-bucket {name} 2>&1; echo {MARK}inactive:{name}; am get-inactive {name} 2>&1"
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
    pub battery_saver: Option<bool>,
    pub data_saver: Option<bool>,
    pub thermal_override: Option<bool>,
    /// The thermal status by name ([`THERMAL`]).
    pub thermal_status: Option<String>,
    pub always_finish_activities: Option<bool>,
    pub storage: Option<Storage>,
    /// The ballast file's size, null when there is none.
    pub ballast_bytes: Option<u64>,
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

/// [`state_script`]'s output read, for the apps in `record`.
pub fn parse_state(text: &str, record: &Record) -> State {
    let mut st = State::default();
    let parts = sections(text);
    let get = |name: &str| parts.iter().find(|(n, _)| *n == name).map(|(_, b)| b.as_str());
    if let Some(b) = get("doze") {
        st.doze = after(b, "mForceIdle=").and_then(|v| v.parse().ok());
        st.idle_state = after(b, "mState=").and_then(|v| v.split_whitespace().next()).map(str::to_owned);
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
    for p in &record.packages {
        let bucket =
            get(&format!("bucket:{}", p.package)).and_then(|b| b.lines().find_map(|l| l.trim().parse::<u32>().ok())).map(bucket_name);
        let inactive = get(&format!("inactive:{}", p.package)).and_then(|b| after(b, "Idle=")).and_then(|v| v.parse().ok());
        st.packages.push(PackageState {
            package: p.package.clone(),
            bucket,
            bucket_before: p.bucket_set.then(|| p.bucket_before.map(bucket_name)).flatten(),
            bucket_set: p.bucket_set,
            inactive,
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
            Kind::TrimMemory | Kind::Kill | Kind::Reset => false,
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
            (Fault::StandbyBucket { package: "com.example.app".into(), bucket: 40 }, vec!["am set-standby-bucket com.example.app rare"]),
            (Fault::StandbyBucket { package: "com.example.app".into(), bucket: 5 }, vec!["am set-standby-bucket com.example.app 5"]),
            (Fault::Inactive { package: "com.example.app".into(), on: true }, vec!["am set-inactive com.example.app true"]),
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
        assert_eq!(refusal("Exception occurred while executing 'set-standby-bucket':\njava.lang.IllegalArgumentException: Cannot set the standby bucket\n").as_deref(), Some("Exception occurred while executing 'set-standby-bucket':"));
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
            }]
        );
        assert_eq!(replug(&st), None);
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
        assert_eq!(replug(&st).map(|a| a.join(" ")).as_deref(), Some("dumpsys battery reset"));
        // API 28: no thermal service, and nothing else printed.
        let old = "@simee:doze\n@simee:thermal\n@simee:low_power\n0\n";
        let st = parse_state(old, &Record::default());
        assert_eq!((st.doze, st.thermal_override, st.thermal_status, st.storage), (None, None, None, None));
        assert_eq!(st.battery_saver, Some(false));
        // Battery saver alone still needs the device on battery.
        let saver = parse_state("@simee:low_power\n1\n", &Record::default());
        assert_eq!(replug(&saver), None);
    }
}
