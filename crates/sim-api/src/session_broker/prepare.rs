//! From a device a session leased to one it can use (#2465): created if nothing matched, booted,
//! answering, the requirement's `state` restored, a `reset` baseline recorded when it has none, the
//! requirement's apps on it. Every
//! step gets what is left of one [`Deadline`], and an open that passes it is refused, never
//! finished late. A device that can't be made ready is given back as it was found.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::disposition::Outcome;
use sim_core::broker::receipt::{AcquisitionPhases, Baseline, BootProfile, NO_PROFILE, ResetBaseline, ResetBaselineKind};
use sim_core::broker::requirement::{self, Provision, Requirement};
use sim_core::device::{DeviceTypeInfo, RuntimeInfo};
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use super::{Listed, lease, refuse, state};

/// `create`'s `created_by` for a device a session made: `reclaim {created_by: "broker"}` finds them.
pub(super) const CREATED_BY: &str = "broker";
/// How long a device that says it is booted gets to answer, within the open's deadline.
const ANSWER_MS: u64 = 60_000;
/// The pause between two looks at a device that doesn't answer yet.
const LOOK_AGAIN: Duration = Duration::from_millis(500);

/// The one deadline of an open: create, boot, readiness and installs share it.
pub(super) struct Deadline<'a> {
    /// Milliseconds since the Unix epoch.
    pub clock: &'a dyn Fn() -> u64,
    pub at_ms: u64,
    pub limit_s: u64,
}

impl Deadline<'_> {
    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    pub fn left_ms(&self) -> u64 {
        self.at_ms.saturating_sub(self.now())
    }

    /// The whole seconds left, at least 1, for a step that takes a timeout.
    pub fn left_s(&self, step: &str) -> Result<u64, Fail> {
        self.check(step).map(|()| self.left_ms().div_ceil(1000).max(1))
    }

    pub fn check(&self, step: &str) -> Result<(), Fail> {
        if self.left_ms() == 0 { Err(Fail::Late(step.to_owned())) } else { Ok(()) }
    }

    /// The refusal of an open that ran out of time at `step`.
    pub fn refusal(&self, step: &str) -> String {
        refuse(Code::NotReady, format!("the device wasn't ready within timeout_s {} ({step})", self.limit_s))
    }
}

/// Why a device couldn't be made ready.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Fail {
    /// The deadline passed at this step.
    Late(String),
    /// This device's fault: another match may do.
    Device(String),
    /// An app this device lacks: another match may have it.
    MissingApp(String),
    /// An app file that didn't install.
    Install(String),
    /// The requirement's state couldn't be restored.
    State(String),
}

/// A device under the session's lease, and what an undo needs to know about it.
pub(super) struct Target<'a> {
    pub id: &'a str,
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
    pub owner: &'a str,
    pub booted: bool,
    /// The broker made it for this session.
    pub created: bool,
    /// The profile an earlier session left on it ([`state::left_on`]).
    pub left_on: Option<&'a str>,
    /// The device type or AVD profile it is of, and on Android its image's API level.
    pub device_type: Option<&'a str>,
    pub api_level: Option<u64>,
    /// The state directory its pool and baseline are in; `None` for a hosted device.
    pub pools: Option<&'a Path>,
}

/// What making a device ready did.
#[derive(Debug, Default)]
pub(super) struct Ready {
    pub phases: AcquisitionPhases,
    /// What the device is put at first; a device made for the session is at it already.
    pub baseline: Option<Baseline>,
    /// What its boot is to use at first, then what it used: none for a device that ran.
    pub profile: Option<BootProfile>,
    /// Its boot was canceled, and has undone itself: the device is off, or another call booted it.
    pub boot_undone: bool,
    /// What the session's end puts the device back to.
    pub reset_baseline: Option<ResetBaseline>,
    /// The apps on the device that weren't before: removed when the session ends.
    pub installed: Vec<String>,
}

/// Whether an entry of `apps` is a file to install rather than an id that must be installed.
pub(super) fn is_file(app: &str) -> bool {
    app.contains(['/', '\\'])
}

/// Refuses `apps` that can't be met before a device is taken: an empty entry, a relative path (the
/// server's directory isn't the caller's) or a file that isn't there.
pub(super) fn check_apps(req: &Requirement) -> Result<(), String> {
    for app in &req.apps {
        let why = if app.trim().is_empty() {
            "is empty: give a bundle or package id, or the absolute path of an app to install"
        } else if is_file(app) && !Path::new(app).is_absolute() {
            "is a relative path: give the app's absolute path"
        } else if is_file(app) && !Path::new(app).exists() {
            "doesn't exist"
        } else {
            continue;
        };
        return Err(refuse(Code::InvalidRequirement, format!("apps: {app:?} {why}")));
    }
    Ok(())
}

pub(super) fn runtimes(t: &mut dyn Methods, platform: Platform) -> Result<Vec<RuntimeInfo>, String> {
    rows(t, "runtimes", platform)
}

pub(super) fn device_types(t: &mut dyn Methods, platform: Platform) -> Result<Vec<DeviceTypeInfo>, String> {
    rows(t, "device_types", platform)
}

fn rows<T: serde::de::DeserializeOwned>(t: &mut dyn Methods, method: &str, platform: Platform) -> Result<Vec<T>, String> {
    let v = t.call(method, &json!({"platform": platform})).map_err(|e| format!("{method}: {e}"))?;
    serde_json::from_value(v).map_err(|e| format!("{method}: {e}"))
}

/// The installed runtimes that run what [`plan`] would create for `req`, whatever its `os` (#5919).
pub(super) fn runtimes_for(t: &mut dyn Methods, req: &Requirement) -> Result<Value, String> {
    let (runtimes, types) = (runtimes(t, req.platform)?, device_types(t, req.platform)?);
    let found = requirement::runtimes_for(req, &runtimes, &types, sim_core::form_factor::host_abi(), super::ios_push());
    let row = |r: &RuntimeInfo| {
        let mut row = json!({"runtime": r.identifier});
        if let Some((release, _)) = requirement::release(r) {
            row["release"] = json!(release);
        }
        if let Some(api) = requirement::api_of(&r.identifier) {
            row["api_level"] = json!(api);
        }
        row
    };
    Ok(found.into_iter().map(row).collect())
}

/// What to create for `req` when no device matches it.
pub(super) fn plan(t: &mut dyn Methods, req: &Requirement) -> Result<Provision, String> {
    let (runtimes, types) = (runtimes(t, req.platform)?, device_types(t, req.platform)?);
    requirement::provision(req, &runtimes, &types, sim_core::form_factor::host_abi(), super::ios_push())
        .map_err(|r| refuse(r.code.into(), format!("no device matches the requirement and none can be created: {}", r.message)))
}

/// Creates the device `plan` says, named after the session, and returns its `devices` row.
pub(super) fn create(t: &mut dyn Methods, platform: Platform, plan: &Provision, session: &str) -> Result<Listed, String> {
    let mut p = json!({"name": session, "platform": platform, "form_factor": plan.form_factor, "created_by": CREATED_BY});
    let (hardware, runtime) = match platform {
        Platform::Ios => ("device_type", "runtime"),
        Platform::Android => ("device", "system_image"),
    };
    if let Some(h) = &plan.hardware {
        p[hardware] = json!(h);
    }
    p[runtime] = json!(plan.runtime);
    let made = t.call("create", &p).map_err(|e| format!("create: {e}"))?;
    let id = made["udid"].as_str().ok_or_else(|| format!("create returned no device: {made}"))?.to_owned();
    Ok(Listed { id, booted: false, row: made })
}

/// The third-party apps on the device.
fn apps(t: &mut dyn Methods, id: &str) -> Result<Vec<String>, String> {
    let v = t.call("apps", &json!({"device": id}))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect())
}

/// The `reset` baseline the session ends at (#5570): the one the device has, else one taken now,
/// before any app of the session's. An existing device that can't be captured is admitted with
/// none, since it can still be used; a device just made that can't be is a broken one.
fn reset_baseline(
    t: &mut dyn Methods,
    target: &Target<'_>,
    state: &Path,
    restored: bool,
    deadline: &Deadline<'_>,
) -> Result<ResetBaseline, Fail> {
    let is = |kind| ResetBaseline { kind, unverified: false, error: None };
    if !target.created && crate::device_reset::recorded(state, target.platform.as_str(), target.id) {
        let lacks = crate::device_reset::lacks_files(state, target.platform.as_str(), target.id);
        let error = lacks.then(|| "it holds no names of the files in shared storage, so a reset leaves those: capture it again".to_owned());
        return Ok(ResetBaseline { error, ..is(ResetBaselineKind::Recorded) });
    }
    let taken = t.call("reset", &json!({"device": target.id, "action": "capture", "owner": target.owner}));
    deadline.check("recording the device's baseline")?;
    let files_error = |v: &serde_json::Value| v["files_error"].as_str().map(str::to_owned);
    match taken {
        Ok(v) if target.created => Ok(ResetBaseline { error: files_error(&v), ..is(ResetBaselineKind::Created) }),
        Ok(v) => Ok(ResetBaseline { unverified: !restored, error: files_error(&v), ..is(ResetBaselineKind::Admission) }),
        Err(e) if target.created => Err(Fail::Device(format!("recording its baseline: {e}"))),
        Err(e) => Ok(ResetBaseline { error: Some(e), ..is(ResetBaselineKind::NoBaseline) }),
    }
}

/// Turns the jobs of the profile `on` on again, before the boot of a device that is off (#6186).
fn take_off(t: &mut dyn Methods, target: &Target<'_>, on: &str) -> Result<(), String> {
    let p = json!({"device": target.id, "name": on, "undo": true, "owner": target.owner});
    let done = t.call("profile", &p).map_err(|e| format!("the jobs of `{on}`, from an earlier session, may still be off: {e}"))?;
    match labels(&[&done["failed"], &done["kept"]]) {
        still if still.is_empty() => Ok(()),
        still => Err(format!("jobs of `{on}`, from an earlier session, are still off: {still}")),
    }
}

/// What a boot with the profile `wanted` did, by its answer; none when it only waited for another call's plain boot.
fn used(wanted: BootProfile, left: Option<String>, booted: &Value) -> Option<BootProfile> {
    let did = &booted["profile"];
    let error = if wanted.name == NO_PROFILE {
        if booted["was_booted"] == true {
            return None;
        }
        None
    } else if let Some(e) = did["error"].as_str() {
        Some(e.to_owned())
    } else if did["name"] != wanted.name.as_str() {
        Some("`boot` didn't say that it applied it".to_owned())
    } else {
        Some(labels(&[&did["failed"]])).filter(|on| !on.is_empty()).map(|on| format!("jobs of it are still on: {on}"))
    };
    let errors: Vec<String> = left.into_iter().chain(error).collect();
    Some(BootProfile { error: (!errors.is_empty()).then(|| errors.join("; ")), ..wanted })
}

/// The launchd labels in `lists`.
fn labels(lists: &[&Value]) -> String {
    let all: Vec<&str> = lists.iter().filter_map(|l| l.as_array()).flatten().filter_map(Value::as_str).collect();
    all.join(", ")
}

/// Boots the device if it is off, waits until it answers, puts it at the requirement's `state`,
/// records its `reset` baseline when it has none, and puts `wanted` on it. On a failure `ready` still says what was installed, for [`give_back`].
pub(super) fn prepare(
    t: &mut dyn Methods,
    target: &Target<'_>,
    wanted: &[String],
    deadline: &Deadline<'_>,
    ready: &mut Ready,
) -> Result<(), Fail> {
    let (id, owner) = (target.id, target.owner);
    if !target.booted {
        let started = deadline.now();
        let left = match (&ready.profile, target.left_on) {
            (Some(wanted), Some(on)) if wanted.name != on => take_off(t, target, on).err(),
            _ => None,
        };
        let mut p = json!({"device": id, "owner": owner, "timeout_s": deadline.left_s("boot")?});
        if let Some(wanted) = ready.profile.as_ref().filter(|w| w.name != NO_PROFILE) {
            p["profile"] = json!(wanted.name);
        }
        // SpringBoard's screen reads: the native reader is for iPhones and iPads.
        if target.platform == Platform::Ios
            && matches!(target.form_factor, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable))
        {
            p["ready"] = json!("ui");
        }
        let booted = t.call("boot", &p);
        ready.boot_undone = booted.as_ref().is_err_and(|e| crate::progress::call_canceled() && crate::methods::boot_undid_itself(e));
        deadline.check("boot")?;
        let booted = booted.map_err(|e| Fail::Device(format!("boot: {e}")))?;
        if booted["ui_ready"] == false {
            return Err(Fail::Device(format!("boot: its screen never read: {}", booted["ui_error"])));
        }
        ready.phases.boot_ms = Some(deadline.now().saturating_sub(started));
        ready.profile = ready.profile.take().and_then(|wanted| used(wanted, left, &booted));
    } else {
        // Left as it is, so nothing is said of it.
        ready.profile = None;
    }
    // A list of apps needs the package manager (installd on iOS): a device that is on and still
    // coming up doesn't answer it.
    let started = deadline.now();
    let mut before = loop {
        match apps(t, id) {
            Ok(list) => break list,
            Err(e) if crate::progress::call_canceled() => return Err(Fail::Device(format!("canceled before it answered: {e}"))),
            Err(e) => {
                deadline.check("waiting for the device to answer")?;
                if deadline.now().saturating_sub(started) >= ANSWER_MS {
                    return Err(Fail::Device(format!("it is on and doesn't answer: {e}")));
                }
                std::thread::sleep(LOOK_AGAIN.min(Duration::from_millis(deadline.left_ms())));
            }
        }
    };
    ready.phases.ready_ms = Some(deadline.now().saturating_sub(started));
    // A device made for the session is at its `state` already.
    if let Some(baseline) = ready.baseline.as_ref().filter(|_| !target.created) {
        let started = deadline.now();
        state::restore(t, id, owner, baseline, deadline)?;
        ready.phases.restore_ms = Some(deadline.now().saturating_sub(started));
        // The restore may have brought apps back: they aren't the session's.
        before = apps(t, id).map_err(|e| Fail::Device(format!("apps: {e}")))?;
    }
    // A hosted device isn't reset: its provider takes it back.
    if let Some(state) = target.pools {
        ready.reset_baseline = Some(reset_baseline(t, target, state, ready.baseline.is_some(), deadline)?);
    }
    if wanted.is_empty() {
        return deadline.check("the last step");
    }
    let started = deadline.now();
    if let Some(missing) = wanted.iter().find(|a| !is_file(a) && !before.contains(a)) {
        // A system app isn't in the short list.
        let all = t.call("apps", &json!({"device": id, "all": true})).map_err(|e| Fail::Device(format!("apps: {e}")))?;
        let has = |a: &String| all.as_array().is_some_and(|l| l.iter().any(|x| x == a.as_str()));
        if wanted.iter().any(|a| !is_file(a) && !has(a)) {
            return Err(Fail::MissingApp(missing.clone()));
        }
    }
    for path in wanted.iter().filter(|a| is_file(a)) {
        deadline.check("installing the apps")?;
        let done = t.call("install", &json!({"device": id, "path": path, "if_changed": true, "owner": owner}));
        // Read whether it worked or not: an install that failed late may have left the app.
        let now = apps(t, id).map_err(|e| Fail::Device(format!("apps: {e}")))?;
        for app in now {
            if !before.contains(&app) && !ready.installed.contains(&app) {
                ready.installed.push(app);
            }
        }
        done.map_err(|e| Fail::Install(format!("{path}: {e}")))?;
    }
    ready.phases.apps_ms = Some(deadline.now().saturating_sub(started));
    deadline.check("installing the apps")
}

/// Uninstalls the apps a session put on the device that are still there: those that went, and what failed.
pub(super) fn remove_apps(t: &mut dyn Methods, device: &str, owner: &str, installed: &[String]) -> (Vec<String>, Vec<String>) {
    if installed.is_empty() {
        return Default::default();
    }
    let there = match apps(t, device) {
        Ok(list) => list,
        Err(e) => return (Vec::new(), vec![format!("apps: {e}")]),
    };
    let (mut gone, mut left) = (Vec::new(), Vec::new());
    for app in installed.iter().filter(|a| there.contains(a)) {
        match t.call("uninstall", &json!({"device": device, "bundle_id": app, "owner": owner})) {
            Ok(_) => gone.push(app.clone()),
            Err(e) => left.push(format!("{app}: {e}")),
        }
    }
    (gone, left)
}

/// Undoes [`prepare`] on a device the session won't use: a created one is deleted, one it booted
/// is shut down, one that ran keeps running without the apps, and a pool's goes back to its pool, which
/// counts it when the device is at `fault` (never for a canceled open). The lease goes last. What couldn't be undone.
///
/// A canceled opening's is a step of the device's undo ([`crate::undo`]): after its boot has undone itself,
/// however long that takes, so its pool hears how the device really is, and without the open once that must answer.
pub(super) fn give_back(t: &mut dyn Methods, target: &Target<'_>, installed: &[String], fault: bool) -> Vec<String> {
    if !crate::progress::call_canceled() {
        return crate::progress::undoing(|| undo(t, target, installed, fault));
    }
    // A hosted device's table stays on this thread.
    let Some(apart) = t.apart() else { return crate::progress::undoing(|| undo(t, target, installed, false)) };
    let (id, owner, pools) = (target.id.to_owned(), target.owner.to_owned(), target.pools.map(Path::to_owned));
    let (platform, booted, created, installed) = (target.platform, target.booted, target.created, installed.to_vec());
    let step = move || {
        let (id, owner, pools) = (&*id, &*owner, pools.as_deref());
        let target =
            Target { id, platform, form_factor: None, owner, booted, created, left_on: None, device_type: None, api_level: None, pools };
        undo(&mut *apart(), &target, &installed, false)
    };
    let _acting = crate::lease::acting(None, Some(target.owner));
    match crate::undo::start(platform, target.id, step) {
        Ok(step) => step
            .wait(crate::undo::until())
            .unwrap_or_else(|| vec![format!("{} is still being given back, so it may be left running", target.id)]),
        Err(theirs) => vec![format!("{theirs}, so {} was left as it is", target.id)],
    }
}

fn undo(t: &mut dyn Methods, target: &Target<'_>, installed: &[String], fault: bool) -> Vec<String> {
    let mut left = Vec::new();
    let p = json!({"device": target.id, "owner": target.owner});
    if !target.created {
        left.extend(remove_apps(t, target.id, target.owner, installed).1);
    }
    if !target.booted
        && let Err(e) = t.call("shutdown", &p)
        && !target.created
    {
        left.push(format!("shutdown {}: {e}", target.id));
    }
    if target.created
        && let Err(e) = t.call("delete", &p)
    {
        left.push(format!("the device made for it is still there: delete {}: {e}", target.id));
    }
    if let Some(state) = target.pools.filter(|_| !target.created) {
        let outcome = match (fault, left.is_empty()) {
            (true, _) => Outcome::Failed,
            (false, true) => Outcome::Clean,
            (false, false) => Outcome::Dirty,
        };
        let now_s = super::unix_now_ms() / 1000;
        left.extend(crate::pool_runner::release(t, state, target.id, target.owner, outcome, now_s).err());
    }
    let _ = lease(t, target.id, "release", target.owner, 1);
    left
}
