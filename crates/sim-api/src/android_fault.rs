//! Android fault injection (#165): `fault` puts a device in a condition (Doze, an app's standby
//! bucket or inactive flag, battery saver, data saver, a thermal status, always-finish, a filled
//! `/data`) or takes it out, acts once (`trim_memory`, `kill`), or clears every condition
//! (`reset`); `fault_state` reads what is active. Everything goes over adb's shell; the commands
//! and the reading of their output are `sim_core::fault`'s.
//!
//! What simee set per app is kept in the AVD's `simee/fault.json`, so `fault_state` names those
//! apps and a reset puts each back in the bucket it had (deleting the AVD clears it with its
//! directory). Device-wide conditions are read from the device itself. iOS has none of these: the
//! methods are Android-only, and the dispatcher says so.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use sim_android::{Android, Device, apps::Adb, procs::ExecLimits};
use sim_core::fault::{self, Argv, Fault, Flag, Kind, PackageRecord, Profile, Record, Target};

use crate::params::{need_str, opt_bool, str_param};

const RECORD_FILE: &str = "fault.json";

/// Runs one command in the guest: its output (stdout then stderr) and exit status.
pub(crate) trait Shell {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String>;

    /// The words to put before a command to run it as root (none when adbd is root, `su 0`), or
    /// why there is no root, as the end of a sentence.
    fn root_prefix(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

impl Shell for Adb {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        let (program, args) = argv.split_first().ok_or("an empty command")?;
        let limits = ExecLimits { timeout: std::time::Duration::from_secs(30), max_bytes: 1 << 20 };
        let ran = self.exec(program, args, &[], limits)?;
        Ok((format!("{}{}", ran.stdout, ran.stderr), ran.exit_code))
    }

    fn root_prefix(&self) -> Result<Vec<String>, String> {
        Adb::root_prefix(self)
    }
}

/// Dispatches `fault` and `fault_state`.
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let record = d.state_dir().map(|dir| dir.join(RECORD_FILE));
    // Parameters are checked before adb is looked for: a bad call says so on a stopped device too.
    let plan = match method {
        "fault" => Some(parse(p)?),
        "fault_state" => None,
        other => return Err(format!("`{other}` isn't a fault method")),
    };
    let adb = d.adb(android)?;
    match plan {
        Some(plan) => apply(&adb, record.as_deref(), &plan),
        None => state(&adb, record.as_deref()),
    }
}

/// One `fault` call's request, its parameters checked.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    Doze(bool),
    LightDoze,
    StandbyBucket {
        package: String,
        bucket: Option<u32>,
    },
    Inactive {
        package: String,
        on: bool,
    },
    BatterySaver(bool),
    DataSaver(bool),
    Thermal(Option<u8>),
    AlwaysFinish(bool),
    Trim {
        target: Target,
        level: &'static str,
    },
    Kill {
        package: String,
    },
    Fill {
        free_bytes: Option<u64>,
    },
    PackageDisable {
        package: String,
        on: bool,
    },
    PackageHide {
        package: String,
        on: bool,
    },
    Hibernate {
        package: String,
        on: bool,
    },
    Selinux(bool),
    ReadonlyData(bool),
    /// The MiB to hold, or `None` to release them.
    Memory {
        mb: Option<u32>,
    },
    Profile {
        profile: &'static Profile,
        package: String,
        on: bool,
    },
    Reset,
}

impl Plan {
    fn kind(&self) -> Kind {
        match self {
            Plan::Doze(_) | Plan::LightDoze => Kind::Doze,
            Plan::StandbyBucket { .. } => Kind::StandbyBucket,
            Plan::Inactive { .. } => Kind::Inactive,
            Plan::BatterySaver(_) => Kind::BatterySaver,
            Plan::DataSaver(_) => Kind::DataSaver,
            Plan::Thermal(_) => Kind::Thermal,
            Plan::AlwaysFinish(_) => Kind::AlwaysFinishActivities,
            Plan::Trim { .. } => Kind::TrimMemory,
            Plan::Kill { .. } => Kind::Kill,
            Plan::Fill { .. } => Kind::StorageFill,
            Plan::PackageDisable { .. } => Kind::PackageDisable,
            Plan::PackageHide { .. } => Kind::PackageHide,
            Plan::Hibernate { .. } => Kind::Hibernate,
            Plan::Selinux(_) => Kind::SelinuxPermissive,
            Plan::ReadonlyData(_) => Kind::ReadonlyData,
            Plan::Memory { .. } => Kind::MemoryPressure,
            Plan::Profile { .. } => Kind::KillProfile,
            Plan::Reset => Kind::Reset,
        }
    }
}

fn given(p: &Value, key: &str) -> bool {
    p.get(key).is_some_and(|v| !v.is_null())
}

/// `fault`'s parameters as a [`Plan`]: a parameter another kind reads is refused, as is `on: false`
/// for a kind that acts once.
pub(crate) fn parse(p: &Value) -> Result<Plan, String> {
    let kind = Kind::parse(need_str(p, "kind")?)?;
    let name = kind.name();
    for key in fault::PARAMS {
        if given(p, key) && !kind.params().contains(key) {
            return Err(format!("`fault` {name} doesn't take `{key}`"));
        }
    }
    let on = opt_bool(p, "on")?.unwrap_or(true);
    let package = || need_str(p, "bundle_id").map(str::to_owned).map_err(|_| format!("`fault` {name} needs `bundle_id` (or `package`)"));
    let when_on = |key: &str| -> Result<Option<&str>, String> {
        match (on, str_param(p, key)) {
            (true, None) => Err(format!("`fault` {name} needs `{key}`")),
            (true, v) => Ok(v),
            (false, None) => Ok(None),
            (false, Some(_)) => Err(format!("`fault` {name} with on: false takes no `{key}`")),
        }
    };
    Ok(match kind {
        Kind::Doze => match (opt_bool(p, "light")?, on) {
            (Some(_), false) => return Err("`fault` doze with on: false takes no `light`: it ends either".into()),
            (Some(true), true) => Plan::LightDoze,
            _ => Plan::Doze(on),
        },
        Kind::StandbyBucket => {
            let bucket = when_on("bucket")?.map(fault::bucket).transpose()?;
            Plan::StandbyBucket { package: package()?, bucket }
        }
        Kind::Inactive => Plan::Inactive { package: package()?, on },
        Kind::BatterySaver => Plan::BatterySaver(on),
        Kind::DataSaver => Plan::DataSaver(on),
        Kind::Thermal => Plan::Thermal(when_on("status")?.map(fault::thermal_status).transpose()?),
        Kind::AlwaysFinishActivities => Plan::AlwaysFinish(on),
        Kind::StorageFill => {
            let free = match (on, p.get("free_mib").filter(|v| !v.is_null())) {
                (true, None) => return Err("`fault` storage_fill needs `free_mib`: the space to leave free on /data".into()),
                (true, Some(v)) => Some(
                    v.as_u64()
                        .ok_or_else(|| format!("`free_mib` must be a whole number of MiB, not {v}"))?
                        .checked_mul(1 << 20)
                        .ok_or_else(|| format!("`free_mib` {v} is more bytes than a disk can hold"))?,
                ),
                (false, None) => None,
                (false, Some(_)) => return Err("`fault` storage_fill with on: false takes no `free_mib`".into()),
            };
            Plan::Fill { free_bytes: free }
        }
        Kind::PackageDisable => Plan::PackageDisable { package: package()?, on },
        Kind::PackageHide => Plan::PackageHide { package: package()?, on },
        Kind::Hibernate => Plan::Hibernate { package: package()?, on },
        Kind::SelinuxPermissive => Plan::Selinux(on),
        Kind::ReadonlyData => Plan::ReadonlyData(on),
        Kind::MemoryPressure => {
            let mb = match (on, p.get("mb").filter(|v| !v.is_null())) {
                (true, None) => return Err(format!("`fault` memory_pressure needs `mb`: the MiB to hold (1 to {})", fault::MEMORY_MAX_MB)),
                (true, Some(v)) => {
                    let mb = v
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| format!("`mb` must be a whole number of MiB, not {v}"))?;
                    fault::memory_start(mb)?;
                    Some(mb)
                }
                (false, None) => None,
                (false, Some(_)) => return Err("`fault` memory_pressure with on: false takes no `mb`".into()),
            };
            Plan::Memory { mb }
        }
        Kind::KillProfile => {
            let id = need_str(p, "profile").map_err(|_| {
                let ids: Vec<&str> = fault::PROFILES.iter().map(|p| p.id).collect();
                format!("`fault` kill_profile needs `profile` ({})", ids.join(", "))
            })?;
            Plan::Profile { profile: fault::profile(id)?, package: package()?, on }
        }
        Kind::TrimMemory | Kind::Kill | Kind::Reset if !on => {
            return Err(format!("`fault` {name} acts once: there is nothing to turn off (`reset` clears every fault)"));
        }
        Kind::TrimMemory => {
            let level = fault::trim_level(need_str(p, "trim_level").map_err(|_| {
                let names: Vec<String> = fault::TRIM_LEVELS.iter().map(|l| l.to_ascii_lowercase()).collect();
                format!("`fault` trim_memory needs `trim_level` ({})", names.join(", "))
            })?)?;
            let target = match (str_param(p, "bundle_id"), p.get("pid").filter(|v| !v.is_null())) {
                (Some(b), None) => Target::Package(b.to_owned()),
                (None, Some(v)) => Target::Pid(
                    v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| format!("`pid` must be a process id, not {v}"))?,
                ),
                _ => return Err("`fault` trim_memory needs `bundle_id` (or `package`) or `pid`, not both".into()),
            };
            Plan::Trim { target, level }
        }
        Kind::Kill => Plan::Kill { package: package()? },
        Kind::Reset => Plan::Reset,
    })
}

/// Runs one command; output that exited non-zero or reads as a refusal is an error naming it.
fn run(sh: &impl Shell, argv: &Argv, ran: &mut Vec<String>) -> Result<String, String> {
    let line = argv.join(" ");
    let (out, code) = sh.run(argv)?;
    ran.push(line.clone());
    check(&line, out, code)
}

/// What `line` printed and exited with, as its output or why it failed.
fn check(line: &str, out: String, code: Option<i32>) -> Result<String, String> {
    if let Some(why) = fault::refusal(&out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    match code {
        Some(0) => Ok(out),
        Some(n) => Err(format!("`{line}` failed (exit {n}): {}", out.trim())),
        None => Err(format!("`{line}` printed too much and was stopped")),
    }
}

fn run_all(sh: &impl Shell, fault: &Fault, ran: &mut Vec<String>) -> Result<(), String> {
    for argv in fault.commands()? {
        run(sh, &argv, ran)?;
    }
    Ok(())
}

/// The record, or an empty one; one that can't be read is an error, never taken for empty (a
/// write would lose the buckets to put back).
fn read_record(path: Option<&Path>) -> Result<Record, String> {
    let Some(path) = path else { return Ok(Record::default()) };
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{} can't be read: {e}; remove it to start over", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the record whole (a temporary file renamed over it); an empty one removes the file.
fn write_record(path: Option<&Path>, record: &Record) -> Result<(), String> {
    let Some(path) = path else {
        return match record.is_empty() {
            true => Ok(()),
            false => Err("this device has no AVD directory to keep what simee set on its apps in".into()),
        };
    };
    if record.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        };
    }
    let dir = path.parent().ok_or("a fault record needs a directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Unique per call, so two writers never share a temporary file (the lock keeps this
    // process's in order; another process's has its own pid).
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp: PathBuf = dir.join(format!("{RECORD_FILE}.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let text = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// What the device has now, for the apps in `record`.
fn read_state(sh: &impl Shell, record: &Record) -> Result<fault::State, String> {
    let script = fault::state_script(record);
    let (out, _) = sh.run(&["sh".to_owned(), "-c".to_owned(), script])?;
    Ok(fault::parse_state(&out, record))
}

/// `fault_state`.
pub(crate) fn state(sh: &impl Shell, record: Option<&Path>) -> Result<Value, String> {
    let record = read_record(record)?;
    serde_json::to_value(read_state(sh, &record)?).map_err(|e| e.to_string())
}

/// The lock one device's record is read, changed and written under: two `fault` calls on one
/// device at once take turns, so neither writes over the other's entry.
fn record_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: Mutex<Option<std::collections::HashMap<PathBuf, Arc<Mutex<()>>>>> = Mutex::new(None);
    let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    locks.get_or_insert_with(Default::default).entry(path.to_owned()).or_default().clone()
}

/// `fault`: the plan's commands, then the state they left.
pub(crate) fn apply(sh: &impl Shell, record_path: Option<&Path>, plan: &Plan) -> Result<Value, String> {
    if let Plan::Profile { profile, package, on } = plan {
        return apply_profile(sh, record_path, profile, package, *on);
    }
    let lock = record_path.map(record_lock);
    let _held = lock.as_ref().map(|l| l.lock().unwrap_or_else(PoisonError::into_inner));
    let mut record = read_record(record_path)?;
    let mut ran = Vec::new();
    let mut out = json!({"kind": plan.kind().name()});
    match plan {
        Plan::Reset => return reset(sh, record_path, record),
        Plan::Doze(on) => unplugged(sh, &record, &Fault::Doze(*on), &mut ran)?,
        Plan::LightDoze => unplugged(sh, &record, &Fault::LightDoze, &mut ran)?,
        Plan::BatterySaver(on) => unplugged(sh, &record, &Fault::BatterySaver(*on), &mut ran)?,
        Plan::DataSaver(on) => run_all(sh, &Fault::DataSaver(*on), &mut ran)?,
        Plan::Thermal(status) => run_all(sh, &Fault::Thermal(*status), &mut ran)?,
        Plan::AlwaysFinish(on) => run_all(sh, &Fault::AlwaysFinishActivities(*on), &mut ran)?,
        Plan::Trim { target, level } => trim(sh, &Fault::TrimMemory { target: target.clone(), level }, &mut ran, &mut out)?,
        Plan::Kill { package } => {
            run_all(sh, &Fault::Kill { package: package.clone() }, &mut ran)?;
            survivor(sh, package, &mut ran)?;
        }
        Plan::Inactive { package, on } => {
            unplugged(sh, &record, &Fault::Inactive { package: package.clone(), on: *on }, &mut ran)?;
            record.note_inactive(package, *on);
            write_record(record_path, &record)?;
            confirm_inactive(sh, package, *on, &mut out)?;
        }
        Plan::StandbyBucket { package, bucket: Some(bucket) } => {
            // The bucket it had, read only the first time: a later set keeps the first one to put back.
            let before = match record.bucket_set(package) {
                true => None,
                false => {
                    let text = run(sh, &fault::get_bucket(package)?, &mut ran)?;
                    text.lines().find_map(|l| l.trim().parse::<u32>().ok())
                }
            };
            run_all(sh, &Fault::StandbyBucket { package: package.clone(), bucket: *bucket }, &mut ran)?;
            record.note_bucket(package, before);
            write_record(record_path, &record)?;
            confirm_bucket(sh, package, *bucket, &mut ran, &mut out)?;
        }
        // An app simee never set a bucket on is left in the one it has: there is nothing to put back.
        Plan::StandbyBucket { package, bucket: None } if !record.bucket_set(package) => out["bucket"] = Value::Null,
        Plan::StandbyBucket { package, bucket: None } => {
            let back = record.clone().take_bucket(package);
            run_all(sh, &Fault::StandbyBucket { package: package.clone(), bucket: back }, &mut ran)?;
            record.take_bucket(package);
            write_record(record_path, &record)?;
            out["bucket"] = json!(fault::bucket_name(back));
        }
        Plan::Fill { free_bytes: Some(target) } => {
            // Sized first, from df's free space plus the old ballast's size (the space a new one
            // is cut from): a target that is refused leaves an earlier fill in place.
            let now = read_state(sh, &Record::default())?;
            let storage = now.storage.ok_or_else(|| format!("`df` of {} printed nothing readable", fault::STORAGE))?;
            let free = storage.free_bytes.saturating_add(now.ballast_bytes.unwrap_or(0));
            let bytes = fault::ballast_size(free, *target)?;
            run(sh, &fault::remove_ballast(), &mut ran)?;
            run_all(sh, &Fault::Fill { bytes }, &mut ran)?;
            out["ballast_bytes"] = json!(bytes);
        }
        Plan::Fill { free_bytes: None } => run_all(sh, &Fault::Unfill, &mut ran)?,
        Plan::PackageDisable { package, on } => {
            let fault = Fault::PackageDisable { package: package.clone(), on: *on };
            package_flag(sh, record_path, &mut record, &mut ran, &mut out, (&fault, Flag::Disabled, "disabled", |s| s.disabled))?;
        }
        Plan::PackageHide { package, on } => {
            let fault = Fault::PackageHide { package: package.clone(), on: *on };
            package_flag(sh, record_path, &mut record, &mut ran, &mut out, (&fault, Flag::Hidden, "hidden", |s| s.hidden))?;
        }
        Plan::Hibernate { package, on } => {
            let fault = Fault::Hibernate { package: package.clone(), on: *on };
            package_flag(sh, record_path, &mut record, &mut ran, &mut out, (&fault, Flag::Hibernated, "hibernated", |s| s.hibernated))?;
        }
        Plan::Selinux(on) => {
            let before = fault::parse_selinux(&run(sh, &fault::getenforce(), &mut ran)?);
            // Permissive before simee touched it: nothing to set, and nothing to put back.
            let was = record.selinux_permissive;
            let already = *on && before.as_deref() == Some("permissive") && !was;
            if !already {
                let cmds = rooted(sh, &Fault::SelinuxPermissive(*on))?;
                // Recorded first, and forgotten if the change is refused: a call that dies half way
                // is one a reset can undo, and one that changed nothing leaves nothing to fail on.
                if *on {
                    record.selinux_permissive = true;
                    write_record(record_path, &record)?;
                }
                let want = if *on { "permissive" } else { "enforcing" };
                let applied = run_root(sh, &cmds, &mut ran).and_then(|()| {
                    let now = fault::parse_selinux(&run(sh, &fault::getenforce(), &mut ran)?);
                    match now.as_deref() == Some(want) {
                        true => Ok(()),
                        false => Err(format!(
                            "`setenforce` ran, but `getenforce` says {}, not {want}",
                            now.as_deref().unwrap_or("nothing readable")
                        )),
                    }
                });
                match applied {
                    Err(e) => {
                        record.selinux_permissive = was;
                        write_record(record_path, &record)?;
                        return Err(e);
                    }
                    Ok(()) if !*on => {
                        record.selinux_permissive = false;
                        write_record(record_path, &record)?;
                    }
                    Ok(()) => {}
                }
            }
            out["already"] = json!(already);
        }
        Plan::ReadonlyData(on) => {
            let before = data_readonly(sh, &mut ran)?;
            let was = record.readonly_data;
            let already = *on && before == Some(true) && !was;
            if !already {
                let cmds = rooted(sh, &Fault::ReadonlyData(*on))?;
                if *on {
                    record.readonly_data = true;
                    write_record(record_path, &record)?;
                }
                let applied = run_root(sh, &cmds, &mut ran).and_then(|()| match data_readonly(sh, &mut ran)? {
                    now if now == Some(*on) => Ok(()),
                    Some(true) => Err("the remount ran, but /data reads as read-only".to_owned()),
                    Some(false) => Err("the remount ran, but /data reads as read-write".to_owned()),
                    None => Err("the remount ran, but /data reads as unreadable".to_owned()),
                });
                match applied {
                    Err(e) => {
                        record.readonly_data = was;
                        write_record(record_path, &record)?;
                        return Err(e);
                    }
                    Ok(()) if !*on => {
                        record.readonly_data = false;
                        write_record(record_path, &record)?;
                    }
                    Ok(()) => {}
                }
            }
            out["already"] = json!(already);
        }
        Plan::Memory { mb: Some(mb) } => {
            // Recorded before the holder is waited for, so a holder that never reports is still stopped by a reset.
            record.memory_pressure = true;
            write_record(record_path, &record)?;
            run_all(sh, &Fault::MemoryPressure { mb: *mb }, &mut ran)?;
            memory_ready(sh, &mut ran)?;
            out["memory_mb"] = json!(mb);
        }
        Plan::Memory { mb: None } => {
            run_all(sh, &Fault::MemoryRelease, &mut ran)?;
            record.memory_pressure = false;
            write_record(record_path, &record)?;
        }
        Plan::Profile { .. } => unreachable!("handled before the lock"),
    }
    let mut st = read_state(sh, &record)?;
    // The device back on its own battery once neither Doze, battery saver nor an inactive app needs it unplugged.
    if matches!(plan, Plan::Doze(false) | Plan::BatterySaver(false) | Plan::Inactive { on: false, .. })
        && let Some(argv) = fault::replug(&st, &record)
    {
        run(sh, &argv, &mut ran)?;
        st = read_state(sh, &record)?;
    }
    out["commands"] = json!(ran);
    out["state"] = serde_json::to_value(st).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Runs a fault's commands as root: with `su 0` in front, or as they are when adbd is root. Without
/// root the error says so, rather than leave it to a bare "Permission denied".
fn run_root(sh: &impl Shell, cmds: &[Argv], ran: &mut Vec<String>) -> Result<(), String> {
    for argv in cmds {
        run(sh, argv, ran)?;
    }
    Ok(())
}

/// A fault's commands with root put in front, checked before anything is recorded or run.
fn rooted(sh: &impl Shell, fault: &Fault) -> Result<Vec<Argv>, String> {
    fault.commands()?.iter().map(|argv| as_root(sh, argv)).collect()
}

fn as_root(sh: &impl Shell, argv: &Argv) -> Result<Argv, String> {
    let mut prefix =
        sh.root_prefix().map_err(|why| format!("`{}` needs root: {why}; use a google_apis or userdebug image", argv.join(" ")))?;
    prefix.extend(argv.iter().cloned());
    Ok(prefix)
}

/// Whether `/data` is mounted read-only, as `/proc/mounts` says.
fn data_readonly(sh: &impl Shell, ran: &mut Vec<String>) -> Result<Option<bool>, String> {
    let argv = fault::data_mount();
    let (text, _) = sh.run(&argv)?;
    ran.push(argv.join(" "));
    Ok(fault::parse_data_readonly(&text))
}

/// Whether a system change is already as a reset would leave it (after a reboot SELinux is
/// enforcing and `/data` writable again, whatever the record says).
fn restored(sh: &impl Shell, system: fault::System) -> Result<bool, String> {
    Ok(match system {
        fault::System::Selinux => fault::parse_selinux(&sh.run(&fault::getenforce())?.0).as_deref() == Some("enforcing"),
        fault::System::ReadonlyData => fault::parse_data_readonly(&sh.run(&fault::data_mount())?.0) == Some(false),
        fault::System::MemoryPressure => false,
    })
}

/// A package fault with its record flag, its name in messages and how the state reads it.
type FlagFault<'a> = (&'a Fault, Flag, &'a str, fn(&fault::PackageState) -> Option<bool>);

/// One app flag (`pm disable-user`, `pm hide`, hibernation): read first, so an app that already
/// was so is left alone and not put back; recorded before the command, so a call that fails half
/// way is one a reset can undo (undoing a flag simee never set is harmless: it was not set before);
/// read back after.
fn package_flag(
    sh: &impl Shell,
    record_path: Option<&Path>,
    record: &mut Record,
    ran: &mut Vec<String>,
    out: &mut Value,
    (fault, flag, what, get): FlagFault<'_>,
) -> Result<(), String> {
    let (package, on) = match fault {
        Fault::PackageDisable { package, on } | Fault::PackageHide { package, on } | Fault::Hibernate { package, on } => (package, *on),
        _ => return Err("not a package fault".into()),
    };
    fault.commands()?;
    let before = read_flag(sh, package, get)?;
    let had = record.has_flag(package, flag);
    let already = on && before == Some(true) && !had;
    if !already {
        if on {
            record.note_flag(package, flag, true);
            write_record(record_path, record)?;
        }
        let done = run_flag(sh, fault, ran).and_then(|()| confirm_flag(sh, package, on, what, get));
        if let Err(e) = done {
            // A refused command (a missing package, an API without the service) changed nothing:
            // the record forgets it, or every later reset would fail on it.
            if on && !had {
                record.note_flag(package, flag, false);
                write_record(record_path, record)?;
            }
            return Err(e);
        }
        if !on {
            record.note_flag(package, flag, false);
            write_record(record_path, record)?;
        }
    }
    out["already"] = json!(already);
    Ok(())
}

/// Runs an app flag's commands: `pm hide` and `unhide` as root where the device gives it, since
/// Android keeps them from adb's shell user (MANAGE_USERS); without root they run as they are, and a
/// refusal says what they need.
fn run_flag(sh: &impl Shell, fault: &Fault, ran: &mut Vec<String>) -> Result<(), String> {
    if !matches!(fault, Fault::PackageHide { .. }) {
        return run_all(sh, fault, ran);
    }
    match rooted(sh, fault) {
        Ok(cmds) => run_root(sh, &cmds, ran),
        Err(no_root) => run_all(sh, fault, ran).map_err(|e| format!("{e} ({no_root})")),
    }
}

/// Whether the app is inactive after a set: `inactive` is what the device says, and a `note` says so
/// when Android kept the app active (one with an exact alarm, a widget or a role it exempts). The set
/// exited 0, so that is reported, not an error, as for a bucket.
fn confirm_inactive(sh: &impl Shell, package: &str, want: bool, out: &mut Value) -> Result<(), String> {
    let now = read_flag(sh, package, |s| s.inactive)?;
    out["inactive"] = json!(now);
    if want && now == Some(false) {
        out["note"] = json!(format!("the command ran, but Android keeps `{package}` active: it exempts some apps from standby"));
    }
    Ok(())
}

/// `am send-trim-memory`; a process already at the level or past it refuses a repeat, and has what
/// was asked: `already`.
fn trim(sh: &impl Shell, fault: &Fault, ran: &mut Vec<String>, out: &mut Value) -> Result<(), String> {
    match run_all(sh, fault, ran) {
        Err(e) if sim_core::shell_error::trim_already_applied(&e) => out["already"] = json!(true),
        done => {
            done?;
            out["already"] = json!(false);
        }
    }
    Ok(())
}

/// Reads the bucket back after a set: `requested` is the one asked for, `bucket` the one in
/// effect, and a `note` says so when Android kept another (API 35 keeps system apps out of
/// `restricted`). The set exited 0, so a different bucket is reported, not an error. A bucket
/// the device can't report is left out.
fn confirm_bucket(sh: &impl Shell, package: &str, want: u32, ran: &mut Vec<String>, out: &mut Value) -> Result<(), String> {
    let text = run(sh, &fault::get_bucket(package)?, ran)?;
    out["requested"] = json!(fault::bucket_name(want));
    let Some(got) = text.lines().find_map(|l| l.trim().parse::<u32>().ok()) else {
        out["bucket"] = Value::Null;
        return Ok(());
    };
    out["bucket"] = json!(fault::bucket_name(got));
    if got != want {
        out["note"] = json!(format!(
            "the command ran, but Android kept `{package}` in {} instead of {}",
            fault::bucket_name(got),
            fault::bucket_name(want)
        ));
    }
    Ok(())
}

/// How long the memory holder gets to read its memory: random bytes from `/dev/urandom` at a few
/// hundred MB/s.
const MEMORY_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Polls the holder's progress file until it says `READY`; a holder that doesn't in time is
/// stopped, and that is the error.
fn memory_ready(sh: &impl Shell, ran: &mut Vec<String>) -> Result<(), String> {
    let started = std::time::Instant::now();
    let poll = fault::memory_poll();
    loop {
        let (out, _) = sh.run(&poll)?;
        ran.push(poll.join(" "));
        if fault::memory_ready(&out) {
            return Ok(());
        }
        if started.elapsed() > MEMORY_WAIT {
            let _ = sh.run(&fault::memory_stop());
            return Err(format!("the memory holder didn't report READY within {} s; it was stopped", MEMORY_WAIT.as_secs()));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// One app's flag as the device reports it now; null when it can't say.
fn read_flag(sh: &impl Shell, package: &str, flag: impl Fn(&fault::PackageState) -> Option<bool>) -> Result<Option<bool>, String> {
    let probe = Record { packages: vec![PackageRecord { package: package.to_owned(), ..PackageRecord::default() }], ..Record::default() };
    Ok(read_state(sh, &probe)?.packages.first().and_then(flag))
}

/// Reads one app's flag after a command that exited 0 (`pm hide` prints the state it ended in,
/// `cmd` can exit 0 on a refusal): a flag the device reports against `want` is an error. One it
/// can't report is trusted.
fn confirm_flag(
    sh: &impl Shell,
    package: &str,
    want: bool,
    what: &str,
    flag: impl Fn(&fault::PackageState) -> Option<bool>,
) -> Result<(), String> {
    match read_flag(sh, package, flag)? {
        Some(got) if got != want => {
            Err(format!("the command ran, but the device says `{package}` is {}{what}", if got { "" } else { "not " }))
        }
        _ => Ok(()),
    }
}

/// `fault {kind: kill_profile}`: each step of the profile as its own call (each takes the record
/// lock in turn), stopping at the first that fails.
fn apply_profile(sh: &impl Shell, record_path: Option<&Path>, profile: &Profile, package: &str, on: bool) -> Result<Value, String> {
    let mut ran = Vec::new();
    let mut steps = Vec::new();
    let mut results = Vec::new();
    for step in profile.steps_for(on) {
        let plan = match step.kind {
            Kind::Doze => Plan::Doze(on),
            Kind::StandbyBucket => {
                let bucket = step.value.filter(|_| on).map(fault::bucket).transpose()?;
                Plan::StandbyBucket { package: package.to_owned(), bucket }
            }
            Kind::Hibernate => Plan::Hibernate { package: package.to_owned(), on },
            Kind::Kill => Plan::Kill { package: package.to_owned() },
            other => return Err(format!("profile `{}` names `{}`, which a profile can't run", profile.id, other.name())),
        };
        let done = apply(sh, record_path, &plan).map_err(|e| format!("kill profile `{}`, step {}: {e}", profile.id, step.kind.name()))?;
        if plan_is_bucket(&plan) {
            let keep = |k: &str| done.get(k).filter(|v| !v.is_null()).map(|v| (k.to_owned(), v.clone()));
            results.push(json!(["bucket", "requested", "note"].into_iter().filter_map(keep).collect::<serde_json::Map<_, _>>()));
        } else {
            results.push(json!({}));
        }
        ran.extend(done["commands"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_owned)));
        steps.push(step.kind.name());
    }
    let record = read_record(record_path)?;
    let state = serde_json::to_value(read_state(sh, &record)?).map_err(|e| e.to_string())?;
    Ok(
        json!({"kind": "kill_profile", "profile": profile.id, "on": on, "steps": steps, "results": results, "commands": ran, "state": state}),
    )
}

fn plan_is_bucket(plan: &Plan) -> bool {
    matches!(plan, Plan::StandbyBucket { bucket: Some(_), .. })
}

/// `am kill` ends only background processes and exits 0 for a foreground one: an app still running
/// after it (given a moment to die) is an error that says why, not a success that did nothing.
fn survivor(sh: &impl Shell, package: &str, ran: &mut Vec<String>) -> Result<(), String> {
    let pidof = fault::pidof(package)?;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // pidof exits 1 with no output when nothing runs: not a failure here.
        let (out, _) = sh.run(&pidof)?;
        ran.push(pidof.join(" "));
        if !out.split_whitespace().any(|w| w.parse::<u32>().is_ok()) {
            return Ok(());
        }
    }
    Err(format!(
        "`am kill {package}` left it running: it is in the foreground, and `am kill` ends only background processes (send it to the background first, or use `terminate`)"
    ))
}

/// Doze, battery saver or an inactive app: on, they unplug the battery first, so a later step that fails plugs it
/// back in (when nothing else needs it unplugged) rather than leave the device on battery with
/// nothing on that `fault_state` would show.
fn unplugged(sh: &impl Shell, record: &Record, fault: &Fault, ran: &mut Vec<String>) -> Result<(), String> {
    let Err(e) = run_all(sh, fault, ran) else { return Ok(()) };
    if !matches!(fault, Fault::Doze(true) | Fault::LightDoze | Fault::BatterySaver(true) | Fault::Inactive { on: true, .. }) {
        return Err(e);
    }
    match read_state(sh, &Record::default()) {
        Ok(st) => match fault::replug(&st, record) {
            Some(argv) => match run(sh, &argv, ran) {
                Ok(_) => Err(e),
                Err(r) => Err(format!("{e}; the battery may still be unplugged ({r}): `fault {{kind: reset}}` plugs it back in")),
            },
            None => Err(e),
        },
        Err(r) => Err(format!("{e}; the battery may still be unplugged ({r}): `fault {{kind: reset}}` plugs it back in")),
    }
}

/// `fault {kind: reset}`: every step runs even when one fails, so one missing service never leaves
/// the rest on; the failures are reported after. An app whose steps failed stays in the record.
fn reset(sh: &impl Shell, record_path: Option<&Path>, mut record: Record) -> Result<Value, String> {
    let mut ran = Vec::new();
    let mut failures = Vec::new();
    let mut failed_apps: Vec<String> = Vec::new();
    for step in fault::reset_plan(&record) {
        // A change the device no longer has (a reboot ends permissive SELinux and a read-only
        // /data) is restored already: nothing to run, and the record forgets it.
        if let Some(system) = step.system
            && restored(sh, system).unwrap_or(false)
        {
            record.clear_system(system);
            continue;
        }
        let argv = match step.system.filter(|s| s.needs_root()) {
            Some(_) => match as_root(sh, &step.argv) {
                Ok(argv) => argv,
                Err(e) => {
                    failures.push(e);
                    continue;
                }
            },
            None if step.root => as_root(sh, &step.argv).unwrap_or_else(|_| step.argv.clone()),
            None => step.argv.clone(),
        };
        let line = argv.join(" ");
        ran.push(line.clone());
        let result = match sh.run(&argv) {
            Ok((out, _)) if step.optional_service && fault::missing_service(&out) => Ok(()),
            Ok((out, code)) => check(&line, out, code).map(drop),
            Err(e) => Err(e),
        };
        match result {
            Err(e) => {
                failures.push(e);
                failed_apps.extend(step.package);
            }
            Ok(()) => step.system.into_iter().for_each(|s| record.clear_system(s)),
        }
    }
    record.packages.retain(|p| failed_apps.contains(&p.package));
    failures.extend(write_record(record_path, &record).err());
    if !failures.is_empty() {
        return Err(format!("fault reset: {}", failures.join("; ")));
    }
    let st = read_state(sh, &record)?;
    Ok(json!({"kind": "reset", "commands": ran, "state": st}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A guest that logs each command and answers from `answer`, a function of its words.
    struct Fake<F: Fn(&str) -> (String, i32)> {
        log: RefCell<Vec<String>>,
        answer: F,
    }

    impl<F: Fn(&str) -> (String, i32)> Shell for Fake<F> {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            let (out, code) = (self.answer)(&line);
            self.log.borrow_mut().push(line);
            Ok((out, Some(code)))
        }
    }

    fn fake<F: Fn(&str) -> (String, i32)>(answer: F) -> Fake<F> {
        Fake { log: RefCell::new(Vec::new()), answer }
    }

    fn quiet(line: &str) -> (String, i32) {
        if line.starts_with("sh -c") {
            return ("@simee:doze\n  mForceIdle=false\n@simee:low_power\n0\n".into(), 0);
        }
        (String::new(), 0)
    }

    fn temp(tag: &str) -> crate::TestStore<PathBuf> {
        crate::TestStore::new(&format!("fault-{tag}"), |dir| dir.join("simee").join(RECORD_FILE))
    }

    /// iOS has no fault methods: the dispatcher answers that they work on Android devices only.
    #[test]
    fn the_fault_methods_are_android_only() {
        for m in ["fault", "fault_state"] {
            assert_eq!(crate::platforms(m), [sim_core::platform::Platform::Android], "{m}");
        }
    }

    #[test]
    fn parameters_are_checked_per_kind() {
        assert_eq!(parse(&json!({"kind": "doze"})), Ok(Plan::Doze(true)));
        assert_eq!(parse(&json!({"kind": "doze", "light": true})), Ok(Plan::LightDoze));
        assert!(parse(&json!({"kind": "doze", "on": false, "light": true})).expect_err("off").contains("ends either"));
        assert_eq!(parse(&json!({"kind": "thermal", "status": "critical"})), Ok(Plan::Thermal(Some(4))));
        assert_eq!(parse(&json!({"kind": "thermal", "on": false})), Ok(Plan::Thermal(None)));
        assert_eq!(
            parse(&json!({"kind": "standby_bucket", "bundle_id": "com.example.app", "bucket": "rare"})),
            Ok(Plan::StandbyBucket { package: "com.example.app".into(), bucket: Some(40) })
        );
        assert_eq!(parse(&json!({"kind": "storage_fill", "free_mib": 512})), Ok(Plan::Fill { free_bytes: Some(512 << 20) }));
        assert_eq!(
            parse(&json!({"kind": "trim_memory", "pid": 4321, "trim_level": "complete"})),
            Ok(Plan::Trim { target: Target::Pid(4321), level: "COMPLETE" })
        );
        let refused = [
            (json!({}), "missing string parameter `kind`"),
            (json!({"kind": "doze", "bucket": "rare"}), "`fault` doze doesn't take `bucket`"),
            (json!({"kind": "kill", "on": false, "bundle_id": "a.b"}), "`fault` kill doesn't take `on`"),
            (json!({"kind": "reset", "free_mib": 1}), "`fault` reset doesn't take `free_mib`"),
            (json!({"kind": "standby_bucket", "bundle_id": "a.b"}), "`fault` standby_bucket needs `bucket`"),
            (json!({"kind": "standby_bucket", "bucket": "rare"}), "`fault` standby_bucket needs `bundle_id` (or `package`)"),
            (json!({"kind": "thermal", "on": false, "status": "light"}), "`fault` thermal with on: false takes no `status`"),
            (json!({"kind": "storage_fill"}), "`fault` storage_fill needs `free_mib`: the space to leave free on /data"),
            (json!({"kind": "storage_fill", "free_mib": -1}), "`free_mib` must be a whole number of MiB, not -1"),
            (
                json!({"kind": "trim_memory", "bundle_id": "a.b"}),
                "`fault` trim_memory needs `trim_level` (hidden, running_moderate, background, running_low, moderate, running_critical, complete)",
            ),
            (
                json!({"kind": "trim_memory", "trim_level": "complete"}),
                "`fault` trim_memory needs `bundle_id` (or `package`) or `pid`, not both",
            ),
            (json!({"kind": "doze", "on": "yes"}), "`on` must be true or false, not \"yes\""),
        ];
        for (p, want) in refused {
            let got = parse(&p).expect_err(&p.to_string());
            assert!(got == want || got.contains(want), "{p}: {got}");
        }
    }

    #[test]
    fn doze_unplugs_then_its_off_replugs_once_nothing_needs_battery() {
        let sh = fake(|line| match line {
            l if l.starts_with("dumpsys deviceidle force-idle") => ("Now forced in to deep idle mode\n".into(), 0),
            l => quiet(l),
        });
        let on = apply(&sh, None, &Plan::Doze(true)).expect("on");
        assert_eq!(on["commands"], json!(["dumpsys battery unplug", "dumpsys deviceidle force-idle deep"]));
        assert_eq!(on["state"]["doze"], json!(false), "the fake device reads as quiet");
        let off = apply(&sh, None, &Plan::Doze(false)).expect("off");
        assert_eq!(off["commands"], json!(["dumpsys deviceidle unforce", "dumpsys battery reset"]));
        // With battery saver still on, the battery stays unplugged.
        let saver = fake(|line| match line {
            l if l.starts_with("sh -c") => ("@simee:low_power\n1\n".into(), 0),
            _ => (String::new(), 0),
        });
        let off = apply(&saver, None, &Plan::Doze(false)).expect("off");
        assert_eq!(off["commands"], json!(["dumpsys deviceidle unforce"]));
        assert_eq!(off["state"]["active"], json!(["battery_saver"]));
    }

    #[test]
    fn kill_of_a_foreground_app_says_it_is_still_running() {
        let sh = fake(|line| match line {
            "pidof -s com.example.app" => ("4321\n".into(), 0),
            l => quiet(l),
        });
        let plan = Plan::Kill { package: "com.example.app".into() };
        let e = apply(&sh, None, &plan).expect_err("foreground");
        assert!(e.contains("in the foreground") && e.contains("terminate"), "{e}");
        assert_eq!(sh.log.borrow()[0], "am kill com.example.app");
        // Background: pidof finds nothing (exit 1), and the kill is a success.
        let sh = fake(|line| if line.starts_with("pidof") { (String::new(), 1) } else { quiet(line) });
        let out = apply(&sh, None, &plan).expect("killed");
        assert_eq!(out["commands"], json!(["am kill com.example.app", "pidof -s com.example.app"]));
    }

    #[test]
    fn a_background_trim_of_a_foreground_app_names_its_cause() {
        let sh = fake(|line| {
            match line {
            l if l.starts_with("am send-trim-memory") => (
                "Exception occurred while executing 'send-trim-memory':\njava.lang.IllegalArgumentException: Unable to set a background trim level on a foreground process\n".into(),
                0,
            ),
            l => quiet(l),
        }
        });
        let plan = Plan::Trim { target: fault::Target::Package("com.example.app".into()), level: "COMPLETE" };
        let e = apply(&sh, None, &plan).expect_err("foreground");
        assert!(e.contains("Unable to set a background trim level") && e.contains("running_critical"), "{e}");
    }

    #[test]
    fn a_refusal_printed_with_exit_zero_is_an_error() {
        let sh = fake(|line| match line {
            l if l.starts_with("dumpsys deviceidle force-idle") => ("Unable to go deep idle; not enabled\n".into(), 0),
            l => quiet(l),
        });
        let e = apply(&sh, None, &Plan::Doze(true)).expect_err("refused");
        assert_eq!(e, "`dumpsys deviceidle force-idle deep` failed: Unable to go deep idle; not enabled");
        let sh = fake(|_| ("".into(), 255));
        assert_eq!(
            apply(&sh, None, &Plan::DataSaver(true)).expect_err("exit"),
            "`cmd netpolicy set restrict-background true` failed (exit 255): "
        );
    }

    #[test]
    fn a_bucket_is_recorded_with_the_one_it_replaced_and_put_back() {
        let path = temp("bucket");
        let sh = fake(|line| match line {
            "am get-standby-bucket com.example.app" => ("30\n".into(), 0),
            l => quiet(l),
        });
        let set = |b| apply(&sh, Some(&path), &Plan::StandbyBucket { package: "com.example.app".into(), bucket: b });
        let first = set(Some(40)).expect("rare");
        assert_eq!(
            first["commands"],
            json!([
                "am get-standby-bucket com.example.app",
                "am set-standby-bucket com.example.app rare",
                "am get-standby-bucket com.example.app"
            ])
        );
        // A second set keeps the first bucket to put back, and doesn't read it again.
        let second = set(Some(45)).expect("restricted");
        assert_eq!(
            second["commands"],
            json!(["am set-standby-bucket com.example.app restricted", "am get-standby-bucket com.example.app"])
        );
        let rec: Record = serde_json::from_slice(&std::fs::read(&path).expect("record")).expect("json");
        assert_eq!((rec.packages[0].bucket_set, rec.packages[0].bucket_before), (true, Some(30)));
        assert!(sh.log.borrow().iter().any(|l| l.starts_with("sh -c") && l.contains("am get-standby-bucket com.example.app 2>&1")));
        let off = set(None).expect("off");
        assert_eq!(off["commands"], json!(["am set-standby-bucket com.example.app frequent"]));
        assert_eq!(off["bucket"], "frequent");
        assert!(!path.exists(), "an empty record goes");
    }

    /// A guest whose `/data` has 4 GiB free beside a ballast of `ballast` bytes, if any.
    fn disk(ballast: Option<u64>) -> impl Fn(&str) -> (String, i32) {
        move |line| match line {
            l if l.starts_with("sh -c") => {
                let mut out = String::from(
                    "@simee:df\nFilesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/dm-5 6082144 1503232 4194304 25% /data\n@simee:ballast\n",
                );
                if let Some(b) = ballast {
                    out.push_str(&format!("{b}\n"));
                }
                (out, 0)
            }
            l => quiet(l),
        }
    }

    #[test]
    fn storage_fill_cuts_a_ballast_from_dfs_free_space() {
        let sh = fake(disk(None));
        let out = apply(&sh, None, &Plan::Fill { free_bytes: Some(1 << 30) }).expect("fill");
        assert_eq!(
            out["commands"],
            json!(["rm -f /data/local/tmp/simee-ballast", "fallocate -l 3221225472 /data/local/tmp/simee-ballast"])
        );
        assert_eq!(out["ballast_bytes"], json!(3u64 << 30));
        let off = apply(&sh, None, &Plan::Fill { free_bytes: None }).expect("off");
        assert_eq!(off["commands"], json!(["rm -f /data/local/tmp/simee-ballast"]));
        // An earlier ballast's space counts as free: the new one replaces it.
        let sh = fake(disk(Some(1 << 30)));
        let out = apply(&sh, None, &Plan::Fill { free_bytes: Some(1 << 30) }).expect("refill");
        assert_eq!(out["ballast_bytes"], json!(4u64 << 30));
    }

    /// A target the disk can't meet is refused before anything runs, so an earlier fill stays.
    #[test]
    fn a_refused_storage_fill_keeps_the_earlier_ballast() {
        let sh = fake(disk(Some(1 << 30)));
        let e = apply(&sh, None, &Plan::Fill { free_bytes: Some(8 << 30) }).expect_err("too little");
        assert!(e.contains("nothing to fill"), "{e}");
        assert!(sh.log.borrow().iter().all(|l| l.starts_with("sh -c")), "nothing but the reading ran: {:?}", sh.log.borrow());
    }

    #[test]
    fn a_free_mib_too_large_for_bytes_is_refused() {
        let e = parse(&json!({"kind": "storage_fill", "free_mib": u64::MAX})).expect_err("overflow");
        assert!(e.contains("more bytes than a disk can hold"), "{e}");
        assert_eq!(
            parse(&json!({"kind": "storage_fill", "free_mib": (u64::MAX >> 20)})),
            Ok(Plan::Fill { free_bytes: Some((u64::MAX >> 20) << 20) })
        );
    }

    /// Doze or battery saver that fails after the battery was unplugged plugs it back in.
    #[test]
    fn a_failed_doze_or_battery_saver_replugs_the_battery() {
        let sh = fake(|line| match line {
            l if l.starts_with("dumpsys deviceidle force-idle") => ("Unable to go deep idle; not enabled\n".into(), 0),
            l => quiet(l),
        });
        let e = apply(&sh, None, &Plan::Doze(true)).expect_err("refused");
        assert!(e.starts_with("`dumpsys deviceidle force-idle deep` failed"), "{e}");
        assert_eq!(sh.log.borrow().last().map(String::as_str), Some("dumpsys battery reset"), "{:?}", sh.log.borrow());
        let sh = fake(|line| match line {
            "settings put global low_power 1" => (String::new(), 1),
            l => quiet(l),
        });
        apply(&sh, None, &Plan::BatterySaver(true)).expect_err("refused");
        assert_eq!(sh.log.borrow().last().map(String::as_str), Some("dumpsys battery reset"));
        // Doze still on from before: the battery stays unplugged for it.
        let sh = fake(|line| match line {
            l if l.starts_with("sh -c") => ("@simee:doze\n  mForceIdle=true\n".into(), 0),
            "settings put global low_power 1" => (String::new(), 1),
            _ => (String::new(), 0),
        });
        apply(&sh, None, &Plan::BatterySaver(true)).expect_err("refused");
        assert!(!sh.log.borrow().iter().any(|l| l == "dumpsys battery reset"), "{:?}", sh.log.borrow());
    }

    /// Turning a bucket off for an app simee never set one on changes nothing.
    #[test]
    fn a_bucket_off_without_a_record_leaves_the_app_alone() {
        let path = temp("nobucket");
        let sh = fake(quiet);
        let off = apply(&sh, Some(&path), &Plan::StandbyBucket { package: "com.example.app".into(), bucket: None }).expect("off");
        assert_eq!(off["commands"], json!([]));
        assert_eq!(off["bucket"], Value::Null);
        assert!(!sh.log.borrow().iter().any(|l| l.contains("set-standby-bucket")), "{:?}", sh.log.borrow());
        assert!(!path.exists());
    }

    /// Two `fault` calls on one device at once both land in its record.
    #[test]
    fn concurrent_faults_on_one_device_keep_every_entry() {
        let path = temp("concurrent");
        std::thread::scope(|s| {
            for i in 0..8 {
                let path = &path;
                s.spawn(move || {
                    let sh = fake(quiet);
                    apply(&sh, Some(path), &Plan::Inactive { package: format!("com.example.app{i}"), on: true }).expect("inactive");
                });
            }
        });
        assert_eq!(read_record(Some(&path)).expect("record").packages.len(), 8);
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("dir")).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(leftovers, [std::ffi::OsString::from(RECORD_FILE)]);
        std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir")).ok();
    }

    #[test]
    fn reset_runs_every_step_tolerates_a_missing_thermal_service_and_clears_the_record() {
        let path = temp("reset");
        let mut rec = Record::default();
        rec.note_bucket("com.example.app", Some(20));
        rec.note_inactive("com.example.app", true);
        write_record(Some(&path), &rec).expect("write");
        let sh = fake(|line| match line {
            "cmd thermalservice reset" => ("cmd: Can't find service: thermalservice\n".into(), 20),
            l => quiet(l),
        });
        let out = apply(&sh, Some(&path), &Plan::Reset).expect("reset");
        assert_eq!(
            out["commands"],
            json!([
                "dumpsys deviceidle unforce",
                "settings put global low_power 0",
                "cmd netpolicy set restrict-background false",
                "cmd thermalservice reset",
                "settings put global always_finish_activities 0",
                "am set-inactive com.example.app false",
                "am set-standby-bucket com.example.app working_set",
                "rm -f /data/local/tmp/simee-ballast",
                "dumpsys battery reset",
            ])
        );
        assert!(!path.exists());
        // A failing step is reported after the rest ran; the app whose step failed stays recorded.
        write_record(Some(&path), &rec).expect("write");
        let sh = fake(|line| match line {
            "am set-inactive com.example.app false" => ("Error: no such package\n".into(), 0),
            l => quiet(l),
        });
        let e = apply(&sh, Some(&path), &Plan::Reset).expect_err("fails");
        assert!(e.starts_with("fault reset: `am set-inactive com.example.app false` failed: Error: no such package"), "{e}");
        assert!(sh.log.borrow().iter().any(|l| l == "dumpsys battery reset"), "the steps after it still ran");
        assert_eq!(read_record(Some(&path)).expect("record").packages.len(), 1);
        std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir")).ok();
    }

    #[test]
    fn a_record_that_cannot_be_read_is_never_overwritten() {
        let path = temp("corrupt");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        std::fs::write(&path, b"{not json").expect("write");
        let sh = fake(quiet);
        let e = apply(&sh, Some(&path), &Plan::Inactive { package: "a.b".into(), on: true }).expect_err("corrupt");
        assert!(e.contains("can't be read") && e.contains("remove it to start over"), "{e}");
        assert!(sh.log.borrow().is_empty(), "nothing ran");
        assert_eq!(std::fs::read(&path).expect("kept"), b"{not json");
        std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir")).ok();
    }

    /// The real adb path: `Adb::exec` against a fake adb that runs exec's line on the host's sh,
    /// with fake guest tools first on its PATH (as adbd hands the line to the guest's shell).
    #[cfg(unix)]
    #[test]
    fn faults_reach_the_guest_through_adb_exec() {
        use sim_android::testing::write_script;
        let root = crate::TestStore::new("fault-adb", |dir| dir);
        let guest = root.join("guest");
        std::fs::create_dir_all(&guest).expect("guest dir");
        write_script(
            &root.join("adb"),
            r#"here="$(cd "$(dirname "$0")" && pwd)"
[ "$1" = "-s" ] && shift 2
[ "$1" = "shell" ] || { echo "fake adb: $*" >&2; exit 2; }
PATH="$here/guest:$PATH" /bin/sh -c "$2""#,
        );
        // Each guest tool logs its words and keeps the settings it is given beside the log.
        let tool = r#"here="$(cd "$(dirname "$0")/.." && pwd)"
echo "$(basename "$0") $*" >> "$here/guest.log"
case "$(basename "$0") $*" in
  "settings put global low_power "*) echo "$4" > "$here/low_power";;
  "settings get global low_power") cat "$here/low_power" 2>/dev/null || echo null;;
  "settings get global "*) echo null;;
  "dumpsys deviceidle") printf '  mForceIdle=false\n  mState=ACTIVE mLightState=ACTIVE\n';;
  "dumpsys "*) ;;
  "cmd netpolicy get restrict-background") echo "Restrict background status: disabled";;
  "cmd "*) ;;
  "df "*) echo "Filesystem 1K-blocks Used Available Use% Mounted on"; echo "/dev/block/dm-5 6082144 1503232 4194304 25% /data";;
  *) ;;
esac"#;
        for name in ["settings", "dumpsys", "cmd", "am", "df", "stat", "fallocate", "rm"] {
            write_script(&guest.join(name), tool);
        }
        let adb = Adb {
            adb: root.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: std::time::Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        };
        let on = apply(&adb, None, &Plan::BatterySaver(true)).expect("battery saver");
        assert_eq!(on["commands"], json!(["dumpsys battery unplug", "settings put global low_power 1"]));
        assert_eq!(on["state"]["battery_saver"], json!(true), "{on}");
        assert_eq!(on["state"]["active"], json!(["battery_saver"]));
        assert_eq!(on["state"]["storage"]["free_bytes"], json!(4_194_304u64 * 1024));
        let off = apply(&adb, None, &Plan::BatterySaver(false)).expect("off");
        assert_eq!(off["commands"], json!(["settings put global low_power 0", "dumpsys battery reset"]));
        assert_eq!(off["state"]["active"], json!([]));
        let fill = apply(&adb, None, &Plan::Fill { free_bytes: Some(1 << 30) }).expect("fill");
        assert_eq!(fill["ballast_bytes"], json!(3u64 << 30));
        let log = std::fs::read_to_string(root.join("guest.log")).expect("guest log");
        assert!(log.contains("fallocate -l 3221225472 /data/local/tmp/simee-ballast\n"), "{log}");
        assert!(log.contains("stat -c %s /data/local/tmp/simee-ballast\n"), "{log}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_new_kinds_are_parsed_with_their_parameters() {
        assert_eq!(
            parse(&json!({"kind": "package_disable", "bundle_id": "com.example.app"})),
            Ok(Plan::PackageDisable { package: "com.example.app".into(), on: true })
        );
        assert_eq!(
            parse(&json!({"kind": "package_hide", "bundle_id": "com.example.app", "on": false})),
            Ok(Plan::PackageHide { package: "com.example.app".into(), on: false })
        );
        assert_eq!(parse(&json!({"kind": "selinux_permissive"})), Ok(Plan::Selinux(true)));
        assert_eq!(parse(&json!({"kind": "readonly_data", "on": false})), Ok(Plan::ReadonlyData(false)));
        assert_eq!(parse(&json!({"kind": "memory_pressure", "mb": 256})), Ok(Plan::Memory { mb: Some(256) }));
        assert_eq!(parse(&json!({"kind": "memory_pressure", "on": false})), Ok(Plan::Memory { mb: None }));
        let Ok(Plan::Profile { profile, package, on }) =
            parse(&json!({"kind": "kill_profile", "profile": "samsung-sleeping", "bundle_id": "com.example.app"}))
        else {
            panic!("a profile")
        };
        assert_eq!((profile.id, package.as_str(), on), ("samsung-sleeping", "com.example.app", true));
        let refused = [
            (json!({"kind": "package_hide"}), "`fault` package_hide needs `bundle_id` (or `package`)"),
            (json!({"kind": "hibernate", "bundle_id": "a.b", "mb": 3}), "`fault` hibernate doesn't take `mb`"),
            (json!({"kind": "selinux_permissive", "bundle_id": "a.b"}), "`fault` selinux_permissive doesn't take `bundle_id`"),
            (json!({"kind": "memory_pressure"}), "`fault` memory_pressure needs `mb`: the MiB to hold (1 to 8192)"),
            (json!({"kind": "memory_pressure", "mb": 0}), "`mb` must be 1 to 8192 MiB, not 0"),
            (json!({"kind": "memory_pressure", "mb": "big"}), "`mb` must be a whole number of MiB"),
            (json!({"kind": "memory_pressure", "on": false, "mb": 5}), "`fault` memory_pressure with on: false takes no `mb`"),
            (json!({"kind": "kill_profile", "bundle_id": "a.b"}), "`fault` kill_profile needs `profile` (samsung-sleeping,"),
            (json!({"kind": "kill_profile", "profile": "oem-x", "bundle_id": "a.b"}), "unknown kill profile `oem-x`"),
            (json!({"kind": "kill_profile", "profile": "samsung-sleeping"}), "`fault` kill_profile needs `bundle_id`"),
            (json!({"kind": "doze", "profile": "samsung-sleeping"}), "`fault` doze doesn't take `profile`"),
        ];
        for (p, want) in refused {
            let got = parse(&p).expect_err(&p.to_string());
            assert!(got.contains(want), "{p}: {got}");
        }
        // A package name that carries shell words never reaches adb.
        let sh = fake(quiet);
        let e = apply(&sh, None, &Plan::PackageHide { package: "a;reboot".into(), on: true }).expect_err("bad");
        assert!(e.contains("isn't an Android package name") && sh.log.borrow().is_empty(), "{e}");
    }

    /// A guest that keeps the flags `pm` and `cmd` set, as the state script reads them back.
    fn flagged() -> Fake<impl Fn(&str) -> (String, i32)> {
        use std::cell::Cell;
        let (disabled, hidden, hibernated) = (Cell::new(false), Cell::new(false), Cell::new(false));
        fake(move |line| match line {
            l if l.starts_with("pm disable-user") => {
                disabled.set(true);
                ("Package com.example.app new state: disabled-user\n".into(), 0)
            }
            l if l.starts_with("pm enable") => {
                disabled.set(false);
                ("Package com.example.app new state: enabled\n".into(), 0)
            }
            l if l.starts_with("pm hide") => {
                hidden.set(true);
                ("Package com.example.app new hidden state: true\n".into(), 0)
            }
            l if l.starts_with("pm unhide") => {
                hidden.set(false);
                ("Package com.example.app new hidden state: false\n".into(), 0)
            }
            l if l.starts_with("cmd app_hibernation set-state") => {
                hibernated.set(l.ends_with("true"));
                (String::new(), 0)
            }
            l if l.starts_with("sh -c") => (
                format!(
                    "@simee:pm:com.example.app\n    User 0: installed=true hidden={} enabled={}\n@simee:hibernation:com.example.app\n{}\n",
                    hidden.get(),
                    if disabled.get() { 3 } else { 0 },
                    hibernated.get()
                ),
                0,
            ),
            _ => (String::new(), 0),
        })
    }

    #[test]
    fn package_faults_apply_read_back_record_and_reset() {
        let path = temp("pkg");
        let sh = flagged();
        let pkg = || "com.example.app".to_owned();
        let on = apply(&sh, Some(&path), &Plan::PackageDisable { package: pkg(), on: true }).expect("disable");
        assert_eq!(on["commands"], json!(["pm disable-user --user 0 com.example.app"]));
        apply(&sh, Some(&path), &Plan::PackageHide { package: pkg(), on: true }).expect("hide");
        let st = apply(&sh, Some(&path), &Plan::Hibernate { package: pkg(), on: true }).expect("hibernate");
        assert_eq!(st["state"]["active"], json!(["package_disable", "package_hide", "hibernate"]));
        assert_eq!(st["state"]["packages"][0]["hidden"], json!(true));
        let rec = read_record(Some(&path)).expect("record");
        assert!(rec.packages[0].disabled && rec.packages[0].hidden && rec.packages[0].hibernated);
        // Off for one leaves the others recorded.
        apply(&sh, Some(&path), &Plan::PackageHide { package: pkg(), on: false }).expect("unhide");
        assert!(!read_record(Some(&path)).expect("record").packages[0].hidden);
        let out = reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset");
        let ran: Vec<String> = out["commands"].as_array().expect("commands").iter().map(|c| c.as_str().expect("str").to_owned()).collect();
        assert!(ran.contains(&"pm enable --user 0 com.example.app".to_owned()), "{ran:?}");
        assert!(ran.contains(&"cmd app_hibernation set-state --user 0 com.example.app false".to_owned()), "{ran:?}");
        assert!(!ran.iter().any(|c| c.starts_with("pm unhide")), "{ran:?}");
        assert!(!path.exists(), "a reset leaves no record");
        assert_eq!(out["state"]["active"], json!([]));
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn a_pm_command_that_changed_nothing_is_an_error_and_not_recorded() {
        let path = temp("nohide");
        // `pm hide` exits 0 and prints the state it ended in: still unhidden.
        let sh = fake(|line| match line {
            l if l.starts_with("pm hide") => ("Package com.example.app new hidden state: false\n".into(), 0),
            l if l.starts_with("sh -c") => ("@simee:pm:com.example.app\n    User 0: installed=true hidden=false enabled=0\n".into(), 0),
            _ => (String::new(), 0),
        });
        let e = apply(&sh, Some(&path), &Plan::PackageHide { package: "com.example.app".into(), on: true }).expect_err("unchanged");
        assert!(e.contains("`com.example.app` is not hidden"), "{e}");
        // Refused: nothing changed, so nothing is recorded, and a reset still works.
        assert!(read_record(Some(&path)).expect("record").is_empty());
        let out = reset(&sh, Some(&path), Record::default()).expect("reset after a refusal");
        assert_eq!(out["kind"], json!("reset"));
        // An exception printed with exit 0 is a refusal.
        let sh = fake(|line| match line {
            l if l.starts_with("cmd app_hibernation") => ("cmd: Can't find service: app_hibernation\n".into(), 0),
            l => quiet(l),
        });
        let e = apply(&sh, Some(&path), &Plan::Hibernate { package: "com.example.app".into(), on: true }).expect_err("API 30");
        assert!(e.contains("Can't find service: app_hibernation"), "{e}");
    }

    #[test]
    fn selinux_is_set_read_back_and_put_back_only_when_simee_set_it() {
        use std::cell::Cell;
        let path = temp("selinux");
        let mode = Cell::new("Enforcing");
        let sh = fake(|line| match line {
            "getenforce" => (format!("{}\n", mode.get()), 0),
            "setenforce 0" => {
                mode.set("Permissive");
                (String::new(), 0)
            }
            "setenforce 1" => {
                mode.set("Enforcing");
                (String::new(), 0)
            }
            l => quiet(l),
        });
        let on = apply(&sh, Some(&path), &Plan::Selinux(true)).expect("on");
        assert_eq!((on["already"].clone(), on["commands"][1].clone()), (json!(false), json!("setenforce 0")));
        assert!(read_record(Some(&path)).expect("record").selinux_permissive);
        let out = reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset");
        assert!(out["commands"].as_array().expect("c").iter().any(|c| c == "setenforce 1"));
        assert_eq!(mode.get(), "Enforcing");
        // Already permissive: nothing set, nothing recorded, so a reset leaves it.
        mode.set("Permissive");
        let on = apply(&sh, Some(&path), &Plan::Selinux(true)).expect("already");
        assert_eq!(on["already"], json!(true));
        assert!(read_record(Some(&path)).expect("record").is_empty());
        // A shell without root: setenforce fails and the error says why.
        let denied = fake(|line| match line {
            "getenforce" => ("Enforcing\n".into(), 0),
            "setenforce 0" => ("setenforce: Couldn't set enforcing status to '0': Permission denied\n".into(), 1),
            l => quiet(l),
        });
        let e = apply(&denied, Some(&path), &Plan::Selinux(true)).expect_err("denied");
        assert!(e.contains("Permission denied"), "{e}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn data_is_remounted_read_only_and_back() {
        use std::cell::Cell;
        let path = temp("ro");
        let ro = Cell::new(false);
        let sh = fake(|line| match line {
            l if l.starts_with("sh -c grep") => {
                (format!("/dev/block/dm-5 /data ext4 {},seclabel 0 0\n", if ro.get() { "ro" } else { "rw" }), 0)
            }
            "mount -o remount,ro /data" => {
                ro.set(true);
                (String::new(), 0)
            }
            "mount -o remount,rw /data" => {
                ro.set(false);
                (String::new(), 0)
            }
            l => quiet(l),
        });
        let on = apply(&sh, Some(&path), &Plan::ReadonlyData(true)).expect("on");
        assert!(on["commands"].as_array().expect("c").iter().any(|c| c == "mount -o remount,ro /data"), "{on}");
        assert!(read_record(Some(&path)).expect("record").readonly_data);
        apply(&sh, Some(&path), &Plan::ReadonlyData(false)).expect("off");
        assert!(!ro.get() && read_record(Some(&path)).expect("record").is_empty());
        // The remount exits 0 but /data is still read-write.
        let stuck = fake(|line| match line {
            l if l.starts_with("sh -c grep") => ("/dev/block/dm-5 /data ext4 rw 0 0\n".into(), 0),
            l => quiet(l),
        });
        let e = apply(&stuck, Some(&path), &Plan::ReadonlyData(true)).expect_err("stuck");
        assert!(e.contains("/data reads as read-write"), "{e}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn memory_pressure_starts_a_holder_waits_for_it_and_stops_it() {
        let path = temp("mem");
        let sh = fake(|line| match line {
            "cat /data/local/tmp/simee-memory-pressure.log" => ("READY\n".into(), 0),
            l if l.starts_with("sh -c") && l.contains("kill -0") => ("@simee:memory\n256\n".into(), 0),
            l => quiet(l),
        });
        let on = apply(&sh, Some(&path), &Plan::Memory { mb: Some(256) }).expect("on");
        assert_eq!(on["memory_mb"], json!(256));
        assert_eq!(on["state"]["memory_pressure_mb"], json!(256));
        assert_eq!(on["state"]["active"], json!(["memory_pressure"]));
        let log = sh.log.borrow().clone();
        // The old holder is stopped, the new one started, and its log read.
        assert!(log[0].contains("kill $p") && log[1].contains("head -c 201326592 /dev/urandom"), "{log:?}");
        assert!(log[2].starts_with("cat "), "{log:?}");
        assert!(read_record(Some(&path)).expect("record").memory_pressure);
        drop(log);
        apply(&sh, Some(&path), &Plan::Memory { mb: None }).expect("off");
        assert!(read_record(Some(&path)).expect("record").is_empty());
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    const DESKCLOCK_AFTER: &str = include_str!("../../sim-core/testdata/kill-profile-api35/api35-deskclock-standby-after-restricted.txt");
    const MAPS_AFTER: &str = include_str!("../../sim-core/testdata/kill-profile-api35/api35-maps-standby-after-restricted.txt");
    const DESKCLOCK_BEFORE: &str = include_str!("../../sim-core/testdata/kill-profile-api35/api35-deskclock-standby-before.txt");
    const HIB_BEFORE: &str = include_str!("../../sim-core/testdata/kill-profile-api35/api35-deskclock-hibernation-before.txt");
    const HIB_AFTER: &str = include_str!("../../sim-core/testdata/kill-profile-api35/api35-deskclock-hibernation-after-true.txt");

    /// A device whose bucket reads `before` until a set, then `after`.
    fn bucketed(before: &'static str, after: &'static str) -> Fake<impl Fn(&str) -> (String, i32)> {
        let set = std::cell::Cell::new(false);
        fake(move |line| match line {
            l if l.starts_with("am set-standby-bucket") => {
                set.set(true);
                quiet(l)
            }
            "am get-standby-bucket com.example.app" => ((if set.get() { after } else { before }).into(), 0),
            l => quiet(l),
        })
    }

    #[test]
    fn a_bucket_android_kept_another_is_reported_with_a_note() {
        let plan = Plan::StandbyBucket { package: "com.example.app".into(), bucket: Some(45) };
        let path = temp("kept");
        let out = apply(&bucketed(DESKCLOCK_BEFORE, DESKCLOCK_AFTER), Some(&path), &plan).expect("set");
        assert_eq!((out["bucket"].clone(), out["requested"].clone()), (json!("working_set"), json!("restricted")));
        assert!(out["note"].as_str().is_some_and(|n| n.contains("kept") && n.contains("working_set") && n.contains("restricted")), "{out}");
        let path = temp("honored");
        let out = apply(&bucketed(DESKCLOCK_BEFORE, MAPS_AFTER), Some(&path), &plan).expect("set");
        assert_eq!((out["bucket"].clone(), out["requested"].clone()), (json!("restricted"), json!("restricted")));
        assert!(out.get("note").is_none(), "{out}");
    }

    #[test]
    fn a_profile_reports_the_bucket_android_kept() {
        let path = temp("profile-kept");
        let sh = bucketed(DESKCLOCK_BEFORE, DESKCLOCK_AFTER);
        let plan = parse(&json!({"kind": "kill_profile", "profile": "doze-restricted", "bundle_id": "com.example.app"})).expect("plan");
        let out = apply(&sh, Some(&path), &plan).expect("on");
        assert_eq!(out["steps"], json!(["doze", "standby_bucket"]));
        assert_eq!(out["results"][0], json!({}));
        assert_eq!(out["results"][1]["bucket"], "working_set");
        assert_eq!(out["results"][1]["requested"], "restricted");
        assert!(out["results"][1]["note"].is_string());
    }

    /// Hibernation confirms through the flag path: the captured `false` then `true` reads.
    #[test]
    fn hibernation_before_and_after_confirms_through_the_flag_path() {
        let path = temp("hib");
        let set = std::cell::Cell::new(false);
        let sh = fake(|line| match line {
            l if l.starts_with("cmd app_hibernation set-state") => {
                set.set(true);
                (String::new(), 0)
            }
            l if l.starts_with("sh -c") => (
                format!(
                    "@simee:pm:com.example.app\n    User 0: installed=true hidden=false enabled=0\n@simee:hibernation:com.example.app\n{}",
                    if set.get() { HIB_AFTER } else { HIB_BEFORE }
                ),
                0,
            ),
            l => quiet(l),
        });
        let out = apply(&sh, Some(&path), &Plan::Hibernate { package: "com.example.app".into(), on: true }).expect("hibernate");
        assert_eq!(out["already"], false);
        // A device that kept the app awake is an error, from the same read.
        let stuck = fake(|line| match line {
            l if l.starts_with("sh -c") => (
                format!(
                    "@simee:pm:com.example.app\n    User 0: installed=true hidden=false enabled=0\n@simee:hibernation:com.example.app\n{HIB_BEFORE}"
                ),
                0,
            ),
            l => quiet(l),
        });
        let path = temp("hib-stuck");
        let e = apply(&stuck, Some(&path), &Plan::Hibernate { package: "com.example.app".into(), on: true }).expect_err("kept");
        assert!(e.contains("the command ran, but the device says"), "{e}");
    }

    #[test]
    fn a_profile_runs_each_step_as_its_own_fault_and_off_undoes_them() {
        let path = temp("profile");
        let sh = flagged();
        let hib = parse(&json!({"kind": "kill_profile", "profile": "samsung-auto-disable", "bundle_id": "com.example.app"})).expect("plan");
        let out = apply(&sh, Some(&path), &hib).expect("on");
        assert_eq!(
            (out["kind"].clone(), out["profile"].clone(), out["steps"].clone()),
            (json!("kill_profile"), json!("samsung-auto-disable"), json!(["hibernate"]))
        );
        assert!(read_record(Some(&path)).expect("record").packages[0].hibernated);
        let off = parse(&json!({"kind": "kill_profile", "profile": "samsung-auto-disable", "bundle_id": "com.example.app", "on": false}))
            .expect("plan");
        apply(&sh, Some(&path), &off).expect("off");
        assert!(read_record(Some(&path)).expect("record").is_empty());
        // Doze plus the restricted bucket: unplug, force-idle, read the bucket, set it; off in reverse.
        let both = fake(|line| match line {
            "am get-standby-bucket com.example.app" => ("10\n".into(), 0),
            l => quiet(l),
        });
        let plan = parse(&json!({"kind": "kill_profile", "profile": "doze-restricted", "bundle_id": "com.example.app"})).expect("plan");
        let out = apply(&both, Some(&path), &plan).expect("on");
        assert_eq!(out["steps"], json!(["doze", "standby_bucket"]));
        let ran = both.log.borrow().clone();
        assert!(ran.contains(&"am set-standby-bucket com.example.app restricted".to_owned()), "{ran:?}");
        let off = parse(&json!({"kind": "kill_profile", "profile": "doze-restricted", "bundle_id": "com.example.app", "on": false}))
            .expect("plan");
        let out = apply(&both, Some(&path), &off).expect("off");
        assert_eq!(out["steps"], json!(["standby_bucket", "doze"]));
        assert!(read_record(Some(&path)).expect("record").is_empty());
        // A kill-only profile has nothing to undo.
        let swipe = parse(&json!({"kind": "kill_profile", "profile": "recents-swipe-kill", "bundle_id": "com.example.app", "on": false}))
            .expect("plan");
        assert_eq!(apply(&both, Some(&path), &swipe).expect("off")["steps"], json!([]));
        // A failing step names the profile and the step.
        let broken = fake(|line| {
            if line.starts_with("cmd app_hibernation") { ("cmd: Can't find service: app_hibernation\n".into(), 0) } else { quiet(line) }
        });
        let e = apply(&broken, None, &hib).expect_err("API 30");
        assert!(e.starts_with("kill profile `samsung-auto-disable`, step hibernate:"), "{e}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn a_package_already_in_the_state_is_left_alone_and_not_put_back() {
        let path = temp("prior");
        // Already disabled and hidden before simee: no command, no record, so a reset leaves it.
        let sh = fake(|line| match line {
            l if l.starts_with("sh -c") => ("@simee:pm:com.example.app\n    User 0: installed=true hidden=true enabled=3\n".into(), 0),
            _ => (String::new(), 0),
        });
        for plan in [
            Plan::PackageDisable { package: "com.example.app".into(), on: true },
            Plan::PackageHide { package: "com.example.app".into(), on: true },
        ] {
            let out = apply(&sh, Some(&path), &plan).expect("already");
            assert_eq!(out["already"], json!(true));
            assert_eq!(out["commands"], json!([]));
        }
        assert!(read_record(Some(&path)).expect("record").is_empty());
        let log = sh.log.borrow().clone();
        assert!(log.iter().all(|l| l.starts_with("sh -c")), "{log:?}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn a_reset_after_a_reboot_finds_selinux_and_data_already_restored() {
        let path = temp("reboot");
        // The record says simee set both; the device rebooted: enforcing, writable, and the shell no longer root.
        let write = |r: &Record| write_record(Some(&path), r).expect("write");
        write(&Record { selinux_permissive: true, readonly_data: true, ..Record::default() });
        let sh = fake(|line| match line {
            "getenforce" => ("Enforcing\n".into(), 0),
            l if l.starts_with("sh -c grep") => ("/dev/block/dm-5 /data ext4 rw,seclabel 0 0\n".into(), 0),
            l if l.starts_with("setenforce") || l.starts_with("mount") => ("Permission denied\n".into(), 1),
            l => quiet(l),
        });
        let out = reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset");
        let ran = sh.log.borrow().clone();
        assert!(!ran.iter().any(|l| l.starts_with("setenforce") || l.starts_with("mount")), "{ran:?}");
        assert_eq!(out["kind"], json!("reset"));
        assert!(!path.exists(), "the record is cleared");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn a_reset_makes_data_writable_before_it_removes_the_fill() {
        let path = temp("order");
        write_record(Some(&path), &Record { readonly_data: true, memory_pressure: true, ..Record::default() }).expect("write");
        let ro = std::cell::Cell::new(true);
        let sh = fake(|line| match line {
            l if l.starts_with("sh -c grep") => (format!("/dev/x /data ext4 {} 0 0\n", if ro.get() { "ro" } else { "rw" }), 0),
            "mount -o remount,rw /data" => {
                ro.set(false);
                (String::new(), 0)
            }
            l => quiet(l),
        });
        reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset");
        let ran = sh.log.borrow().clone();
        let at = |needle: &str| ran.iter().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle} in {ran:?}"));
        assert!(at("remount,rw") < at("rm -f /data/local/tmp/simee-ballast"));
        assert!(at("remount,rw") < at("read p m <"));
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    type Guest = Fake<fn(&str) -> (String, i32)>;

    /// A guest without root: `root_prefix` says why.
    struct NoRoot(Guest);

    impl Shell for NoRoot {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.0.run(argv)
        }

        fn root_prefix(&self) -> Result<Vec<String>, String> {
            Err("adbd isn't root and `su 0` isn't there".into())
        }
    }

    #[test]
    fn the_root_kinds_say_when_there_is_no_root_and_use_su_when_there_is() {
        fn enforcing(line: &str) -> (String, i32) {
            match line {
                "getenforce" => ("Enforcing\n".into(), 0),
                l if l.starts_with("sh -c grep") => ("/dev/x /data ext4 rw 0 0\n".into(), 0),
                l => quiet(l),
            }
        }
        let no = NoRoot(fake(enforcing as fn(&str) -> (String, i32)));
        let e = apply(&no, None, &Plan::Selinux(true)).expect_err("no root");
        assert!(
            e.contains("`setenforce 0` needs root: adbd isn't root and `su 0` isn't there; use a google_apis or userdebug image"),
            "{e}"
        );
        let e = apply(&no, None, &Plan::ReadonlyData(true)).expect_err("no root");
        assert!(e.contains("`mount -o remount,ro /data` needs root"), "{e}");
        assert!(!no.0.log.borrow().iter().any(|l| l.starts_with("setenforce") || l.starts_with("mount")));
        // Through `su 0`: the command is run behind it.
        struct Su(Guest);
        impl Shell for Su {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                self.0.run(argv)
            }
            fn root_prefix(&self) -> Result<Vec<String>, String> {
                Ok(vec!["su".into(), "0".into()])
            }
        }
        let su = Su(fake(enforcing as fn(&str) -> (String, i32)));
        // The fake stays enforcing, so the read-back fails: the command still ran behind `su 0`.
        let _ = apply(&su, Some(&temp("su")), &Plan::Selinux(true));
        assert!(su.0.log.borrow().contains(&"su 0 setenforce 0".to_owned()), "{:?}", su.0.log.borrow());
    }

    #[test]
    fn hiding_and_unhiding_an_app_run_as_root_where_there_is_one() {
        struct Su<F: Fn(&str) -> (String, i32)>(Fake<F>);
        impl<F: Fn(&str) -> (String, i32)> Shell for Su<F> {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                self.0.run(argv)
            }
            fn root_prefix(&self) -> Result<Vec<String>, String> {
                Ok(vec!["su".into(), "0".into()])
            }
        }
        // API 36: `pm hide` as adb's own user is a SecurityException.
        let hidden = std::cell::Cell::new(false);
        let sh = Su(fake(move |line: &str| match line {
            "su 0 pm hide --user 0 com.example.app" => {
                hidden.set(true);
                ("Package com.example.app new hidden state: true\n".into(), 0)
            }
            "su 0 pm unhide --user 0 com.example.app" => {
                hidden.set(false);
                ("Package com.example.app new hidden state: false\n".into(), 0)
            }
            l if l.starts_with("pm ") => {
                ("java.lang.SecurityException: Access denied, requires: android.permission.MANAGE_USERS\n".into(), 255)
            }
            l if l.starts_with("sh -c") => {
                (format!("@simee:pm:com.example.app\n    User 0: installed=true hidden={} enabled=0\n", hidden.get()), 0)
            }
            _ => (String::new(), 0),
        }));
        let path = temp("hideroot");
        let on = apply(&sh, Some(&path), &Plan::PackageHide { package: "com.example.app".into(), on: true }).expect("hide");
        assert_eq!(on["state"]["active"], json!(["package_hide"]));
        let off = reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset");
        assert!(off["commands"].as_array().expect("c").iter().any(|c| c == "su 0 pm unhide --user 0 com.example.app"), "{off}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn an_inactive_app_needs_the_battery_unplugged_and_says_when_android_keeps_it_active() {
        // Android calls no app idle while the device charges; `exempt` never is.
        fn guest(exempt: bool) -> Fake<impl Fn(&str) -> (String, i32)> {
            let (plugged, idle) = (std::cell::Cell::new(true), std::cell::Cell::new(false));
            fake(move |line| {
                match line {
                    "dumpsys battery unplug" => plugged.set(false),
                    "dumpsys battery reset" => plugged.set(true),
                    l if l.starts_with("am set-inactive") => idle.set(l.ends_with("true")),
                    l if l.starts_with("sh -c") => {
                        let now = idle.get() && !plugged.get() && !exempt;
                        return (
                            format!("@simee:doze\n  mForceIdle=false\n@simee:low_power\n0\n@simee:inactive:com.example.app\nIdle={now}\n"),
                            0,
                        );
                    }
                    _ => {}
                }
                (String::new(), 0)
            })
        }
        let path = temp("inactive");
        let plan = |on| Plan::Inactive { package: "com.example.app".into(), on };
        let sh = guest(false);
        let on = apply(&sh, Some(&path), &plan(true)).expect("on");
        assert_eq!((on["inactive"].clone(), on["note"].clone()), (json!(true), Value::Null));
        // Doze's off leaves the device on battery: the app still needs it.
        let doze = apply(&sh, Some(&path), &Plan::Doze(false)).expect("doze off");
        assert!(!doze["commands"].to_string().contains("battery reset"), "{doze}");
        let off = apply(&sh, Some(&path), &plan(false)).expect("off");
        assert_eq!(off["commands"], json!(["am set-inactive com.example.app false", "dumpsys battery reset"]));
        let kept = apply(&guest(true), Some(&path), &plan(true)).expect("ran");
        assert_eq!(kept["inactive"], json!(false));
        assert!(kept["note"].as_str().is_some_and(|n| n.contains("com.example.app")), "{kept}");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }

    #[test]
    fn a_repeated_trim_is_already_applied_and_another_refusal_an_error() {
        let plan = Plan::Trim { target: fault::Target::Package("com.example.app".into()), level: "COMPLETE" };
        let why = |cause: &'static str| {
            fake(move |line: &str| match line {
                l if l.starts_with("am send-trim") => {
                    (format!("Exception occurred while executing 'send-trim-memory':\njava.lang.IllegalArgumentException: {cause}\n"), 255)
                }
                l => quiet(l),
            })
        };
        let again = apply(&why("Unable to set a higher trim level than current level"), None, &plan).expect("has it");
        assert_eq!(again["already"], json!(true));
        assert_eq!(apply(&fake(quiet), None, &plan).expect("first")["already"], json!(false));
        assert!(apply(&why("Unknown process: com.example.app"), None, &plan).expect_err("none").contains("Unknown process"));
    }

    #[test]
    fn a_refused_command_leaves_no_record_and_reset_still_works() {
        let path = temp("refused");
        let sh = fake(|line| match line {
            l if l.starts_with("cmd app_hibernation") => ("cmd: Can't find service: app_hibernation\n".into(), 0),
            l if l.starts_with("pm disable-user") => {
                ("Error: java.lang.IllegalArgumentException: Unknown package: com.example.missing\n".into(), 1)
            }
            "setenforce 0" => ("setenforce: Couldn't set enforcing status to '0': Permission denied\n".into(), 1),
            "getenforce" => ("Enforcing\n".into(), 0),
            l => quiet(l),
        });
        let plans = [
            Plan::Hibernate { package: "com.example.app".into(), on: true },
            Plan::PackageDisable { package: "com.example.missing".into(), on: true },
            Plan::Selinux(true),
        ];
        for plan in &plans {
            apply(&sh, Some(&path), plan).expect_err("refused");
            assert!(read_record(Some(&path)).expect("record").is_empty(), "{plan:?}");
            assert!(!path.exists(), "{plan:?}: no file at all");
        }
        reset(&sh, Some(&path), read_record(Some(&path)).expect("record")).expect("reset works");
        let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("dir"));
    }
}
