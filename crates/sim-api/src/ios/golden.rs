//! iOS goldens (#1100): `golden_ensure`, `golden_list` and `boot_many {clone_from, count}`'s
//! clones. What a golden is, the registry file and every decision are `sim_apple_tooling::ios_golden`;
//! this module asks the simulator service and does the work.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sim_apple_tooling::ios_golden::{self as reg, Ensure, Golden, Validity};
use sim_core::boot_watch::{self, Watchdog};
use sim_core::clone_slots::{Outcome, Slots};
use sim_core::device::{DeviceState, RuntimeInfo};
use sim_core::platform::Platform;
use sim_coresim::{Context, Device};

use super::{Session, boot_device, boot_plan, shutdown_device};
use crate::params::{err, need_str, opt_bool, str_param};
use crate::settle::round;

/// How long a golden's shutdown may take before the build gives up.
const SHUTDOWN: Duration = Duration::from_secs(120);

/// How long a call waits for the build lock (another golden being built) or a golden's clones.
const LOCK_WAIT: Duration = Duration::from_secs(600);

fn lock_deadline() -> Instant {
    Instant::now() + LOCK_WAIT
}

/// The state directory the registry lives in.
fn state() -> Result<PathBuf, String> {
    crate::state_dir().ok_or_else(|| "no state directory for the golden registry: set HOME or SIMEE_STATE_DIR".into())
}

/// The registry as it is, or empty when there is no state directory or the file can't be read:
/// for labeling a listing only. Never for a decision that protects a golden.
pub(crate) fn registry_or_empty() -> reg::Registry {
    state().ok().and_then(|s| reg::read(&s).ok()).unwrap_or_default()
}

/// `boot_many`'s refusal of a golden among the devices it was given (exact UDIDs and names). A
/// registry that can't be read is an error naming the file: a golden can't be told from another
/// device, and booting one changes what every clone starts from.
pub(crate) fn refuse_goldens(devices: &[(String, String)]) -> Result<(), String> {
    refuse_goldens_in(crate::state_dir().as_deref(), devices)
}

fn refuse_goldens_in(state: Option<&Path>, devices: &[(String, String)]) -> Result<(), String> {
    // No state directory: no registry was ever written, so no golden exists.
    let r = match state {
        Some(dir) => reg::read(dir).map_err(|e| format!("boot_many can't tell whether a device is a golden: {e}"))?,
        None => reg::Registry::default(),
    };
    reg::refuse_goldens(&r, devices.iter().map(|(u, n)| (u.as_str(), n.as_str())))
}

/// Whether the simulator is a golden. A registry that can't be read is an error, as in [`refuse_goldens`].
pub(crate) fn is_golden(udid: &str) -> Result<bool, String> {
    let Some(dir) = crate::state_dir() else { return Ok(false) };
    let r = reg::read(&dir).map_err(|e| format!("can't tell whether {udid} is a golden: {e}"))?;
    Ok(r.goldens.iter().any(|g| g.udid.eq_ignore_ascii_case(udid)))
}

/// The Xcode simee uses, as `27.2.0 (27B52)`, when its `version.plist` can be read.
fn xcode_label() -> Option<String> {
    let dir = sim_apple_tooling::xcode_host::developer_dir().ok()?;
    let app = sim_core::support::xcode_app(&dir)?;
    let plist = std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok()?;
    let (v, build) = sim_core::support::xcode_version(&plist)?;
    let version = format!("{}.{}.{}", v.major, v.minor, v.patch);
    Some(match build {
        Some(b) => format!("{version} ({b})"),
        None => version,
    })
}

/// How `g` stands on this host: whether its device is in the set and the build installed under
/// its runtime's identifier.
fn judge(ctx: &Context, runtimes: &[RuntimeInfo], g: &Golden) -> Validity {
    let build = runtimes.iter().find(|r| r.available && r.identifier.eq_ignore_ascii_case(&g.runtime)).map(|r| r.build.as_str());
    reg::validity(g, ctx.device(&g.udid).is_ok(), build)
}

fn golden_json(g: &Golden, v: &Validity) -> Value {
    let mut j = json!({
        "udid": g.udid,
        "name": g.name,
        "device_type": g.device_type,
        "runtime": g.runtime,
        "runtime_build": g.runtime_build,
        "xcode": g.xcode,
        "created_unix": g.created_unix,
        "set": g.set,
        "profile": g.profile,
        "valid": v.is_valid(),
        "stale_reason": v.reason(),
        "settled": g.settled,
    });
    if let Some(why) = &g.unsettled {
        j["unsettled"] = json!(why);
    }
    j
}

/// `golden_list`: the goldens of the call's device set, each judged now.
pub(super) fn list(s: &mut Session) -> Result<Value, String> {
    let set = s.set()?;
    let r = reg::read(&state()?)?;
    let ctx = s.ctx()?;
    let runtimes = ctx.runtimes().map_err(err)?;
    Ok(Value::Array(r.goldens.iter().filter(|g| g.set == set).map(|g| golden_json(g, &judge(ctx, &runtimes, g))).collect()))
}

/// The settle and timeout options of `p` for the golden's one boot, and its recipe's profile
/// (#2736): settle always on, nothing else of a farm boot (no shaper or environment: a clone
/// inherits neither). The profile shapes the golden's data (what its first boot downloads and
/// stores), which every clone inherits; its disables live on the host by UDID, so a clone boots
/// with whatever profile its own boot names.
fn boot_params(p: &Value) -> Value {
    let mut b = json!({"settle": true});
    for (k, v) in p.as_object().into_iter().flatten() {
        if k == "timeout_s" || (k.starts_with("settle_") && k != "settle") || (k == "profile" && !v.is_null()) {
            b[k] = v.clone();
        }
    }
    b
}

/// `golden_ensure`'s recipe: the launchd profile its one boot runs with, if any.
fn recipe(p: &Value) -> Result<Option<&'static str>, String> {
    Ok(super::profile_param(p)?.map(|profile| profile.name))
}

/// What `golden_ensure` reads of `p` besides the device type and runtime, as text: what the
/// schema's defaults are checked against.
#[cfg(test)]
pub(crate) fn options_text(p: &Value) -> Result<String, String> {
    let rebuild = opt_bool(p, "rebuild")?.unwrap_or(false);
    let keep = keep_unsettled(p)?;
    boot_plan(&boot_params(p), 1, true, || Ok(Vec::new())).map(|plan| format!("rebuild {rebuild}, keep unsettled {keep}, {plan:?}"))
}

/// `on_unsettled`: whether a golden whose boot didn't settle is kept (#6023); by default it is deleted.
fn keep_unsettled(p: &Value) -> Result<bool, String> {
    match str_param(p, "on_unsettled") {
        None | Some("delete") => Ok(false),
        Some("keep") => Ok(true),
        Some(other) => Err(format!("unknown on_unsettled `{other}` (delete, keep)")),
    }
}

/// Why a device isn't deleted now: its boot call was abandoned at its deadline and is still
/// blocked in the simulator service (#2380), and a device is never deleted under its own boot.
fn kept_mid_boot(udid: &str, watchdog: &Watchdog) -> Option<String> {
    watchdog.outstanding(&boot_watch::boot_call(udid)).then(|| {
        format!(
            "{KEPT}: {udid}'s boot call is still stuck in the simulator service, so it wasn't deleted under it; delete it with \
             `simee delete {udid}` once the service answers"
        )
    })
}

/// How [`kept_mid_boot`]'s answer starts.
const KEPT: &str = "kept";

/// What a golden's build does to devices: the simulator service ([`Service`]), or a test's fake.
trait Devices {
    /// Makes a device: its UDID.
    fn create(&self, name: &str, device_type: &str, runtime: &str) -> Result<String, String>;
    /// Boots it with `golden_ensure`'s params until it settles, runs out of time or is canceled;
    /// `launched` is set just before a boot this call issues itself.
    fn boot(&self, udid: &str, p: &Value, launched: &Cell<bool>) -> Result<Value, String>;
    /// Whether it is shut down; `None` when it isn't in the set.
    fn is_off(&self, udid: &str) -> Option<bool>;
    /// Shuts it down and waits until it is.
    fn shut_down(&self, udid: &str) -> Result<(), String>;
    fn delete(&self, udid: &str) -> Result<(), String>;
    /// Why it can't be touched now ([`kept_mid_boot`]).
    fn stuck(&self, udid: &str) -> Option<String>;
    /// The same devices for another thread.
    fn apart(&self) -> Apart;
}

/// Runs what it is given on [`Devices`] made on the thread it is called on; `Err` when they can't be reached.
type Apart = Box<dyn FnOnce(&mut dyn FnMut(&dyn Devices)) -> Result<(), String> + Send>;

struct Service<'a> {
    ctx: &'a Context,
    set: Result<Option<String>, String>,
    open: super::Opener,
}

impl Service<'_> {
    fn of(s: &mut Session) -> Result<Service<'_>, String> {
        let (set, open) = (s.set(), s.opener());
        Ok(Service { ctx: s.ctx()?, set, open })
    }
}

impl Devices for Service<'_> {
    fn create(&self, name: &str, device_type: &str, runtime: &str) -> Result<String, String> {
        self.ctx.create(name, device_type, runtime).map(|d| d.info().udid).map_err(err)
    }

    fn boot(&self, udid: &str, p: &Value, launched: &Cell<bool>) -> Result<Value, String> {
        let plan = boot_plan(&boot_params(p), 1, true, || Ok(Vec::new()))?;
        let launching = || {
            if crate::progress::call_canceled() {
                return Err(format!("{} before the boot", crate::settle::CANCELED));
            }
            crate::progress::launching().inspect(|()| launched.set(true))
        };
        boot_device(&self.ctx.device(udid).map_err(err)?, &plan, &launching, &crate::progress::call_canceled)
    }

    fn is_off(&self, udid: &str) -> Option<bool> {
        self.ctx.device(udid).ok().map(|d| d.state() == DeviceState::Shutdown)
    }

    fn shut_down(&self, udid: &str) -> Result<(), String> {
        let d = self.ctx.device(udid).map_err(err)?;
        shutdown_device(&d)?;
        let since = Instant::now();
        while d.state() != DeviceState::Shutdown {
            if since.elapsed() >= SHUTDOWN {
                return Err(format!("it didn't shut down within {} s", since.elapsed().as_secs()));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn delete(&self, udid: &str) -> Result<(), String> {
        self.ctx.delete(&self.ctx.device(udid).map_err(err)?).map_err(err)
    }

    fn stuck(&self, udid: &str) -> Option<String> {
        kept_mid_boot(udid, &boot_watch::WATCHDOG)
    }

    fn apart(&self) -> Apart {
        // The service's objects stay on the thread that made them.
        let (set, open) = (self.set.clone(), self.open.clone());
        Box::new(move |f| {
            let mut s = Session::with_opener(open);
            s.use_set(set);
            f(&Service::of(&mut s)?);
            Ok(())
        })
    }
}

/// Shuts down a device this call `launched`, if it is on. `Err` is why it was left as it is: its
/// boot call is still outstanding, or another call booted it. A step of its undo ([`step`]).
fn stop_ours(devices: &dyn Devices, udid: &str, launched: bool) -> Result<(), String> {
    if let Some(kept) = devices.stuck(udid) {
        return Err(kept);
    }
    if devices.is_off(udid) != Some(false) {
        return Ok(());
    }
    if !launched {
        return Err(format!("{KEPT}: {udid} is running and this call didn't boot it, so it was left as it is"));
    }
    crate::progress::undoing(|| devices.shut_down(udid)).map_err(|e| format!("{KEPT}: shutting {udid} down failed ({e})"))
}

/// Begins `what` on `udid` as a step of its undo ([`crate::undo::start`]), on a thread of its own: the call
/// waits for it no longer than it may. `Err` says why the device is left as it is: another owner has leased it.
fn step<T: Send + 'static>(
    devices: &dyn Devices,
    udid: &str,
    what: impl FnOnce(&dyn Devices) -> Result<T, String> + Send + 'static,
) -> Result<crate::undo::Step<Result<T, String>>, String> {
    let apart = devices.apart();
    let run = move || {
        let (mut what, mut done) = (Some(what), None);
        apart(&mut |devices| done = what.take().map(|what| what(devices)))?;
        done.unwrap_or_else(|| Err("the device couldn't be reached".to_owned()))
    };
    crate::undo::start(Platform::Ios, udid, run).map_err(|theirs| left_to(udid, &theirs))
}

/// [`step`], and what came of it by the time the call answers.
fn undone<T: Send + 'static>(
    devices: &dyn Devices,
    udid: &str,
    what: impl FnOnce(&dyn Devices) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let begun = step(devices, udid, what)?;
    begun.wait(crate::undo::answer_by(Platform::Ios)).unwrap_or_else(|| Err(goes_on(udid)))
}

/// What is said of a device whose undo goes on after the call.
fn goes_on(udid: &str) -> String {
    format!("{KEPT} for now: {udid} is still being shut down or deleted, so it may be left behind")
}

fn left_to(udid: &str, theirs: &str) -> String {
    format!("{KEPT}: {theirs}, so {udid} was left as it is")
}

/// Deletes a device a build or a farm made and couldn't finish, shutting it down first
/// ([`stop_ours`]). One that won't shut down is still tried: the service may delete it.
fn discard(devices: &dyn Devices, udid: &str, launched: bool) -> String {
    let id = udid.to_owned();
    undone(devices, udid, move |devices| Ok(discard_here(devices, &id, launched))).unwrap_or_else(|why| why)
}

/// [`discard`] on this thread, a step of the device's undo.
fn discard_here(devices: &dyn Devices, udid: &str, launched: bool) -> String {
    let stopped = stop_ours(devices, udid, launched);
    if let Err(given_up) = crate::undo::still_ours() {
        return format!("{KEPT}: {given_up}");
    }
    if let Err(kept) = stopped
        && (devices.stuck(udid).is_some() || !launched)
    {
        return kept;
    }
    match devices.delete(udid) {
        Ok(()) => "the device was deleted".into(),
        Err(e) => format!("deleting the device failed too ({e})"),
    }
}

/// `golden_ensure {device_type, runtime, name?, rebuild?, timeout_s?, settle_*?}`: the valid
/// golden of that device type and runtime in the call's set, or a new one: created, booted once
/// until settled, shut down, then recorded. A stale one (its runtime's build changed, its device
/// gone) is deleted and replaced. One build runs at a time on the host (the registry's build
/// lock), and a golden of the same key built meanwhile is returned.
pub(super) fn ensure(s: &mut Session, p: &Value) -> Result<Value, String> {
    let state = state()?;
    let set = s.set()?;
    if let Some(set) = &set {
        std::fs::create_dir_all(set).map_err(|e| format!("the device set {set}: {e}"))?;
    }
    let rebuild = opt_bool(p, "rebuild")?.unwrap_or(false);
    let profile = recipe(p)?;
    let keep = keep_unsettled(p)?;
    let ctx = s.ctx()?;
    let dt_query = need_str(p, "device_type")?;
    let types = ctx.device_types().map_err(err)?;
    let dt = types
        .iter()
        .find(|t| t.identifier.eq_ignore_ascii_case(dt_query))
        .or_else(|| types.iter().find(|t| t.name.eq_ignore_ascii_case(dt_query)))
        .ok_or_else(|| format!("no device type `{dt_query}` (see `device_types`)"))?
        .clone();
    let runtimes = ctx.runtimes().map_err(err)?;
    // The runtime the way `create` resolves it: an identifier, a name, a version or `latest`, one
    // that runs the device type (a bare `27.2` is the general iOS 27.2, #4200).
    let rt = sim_core::device::pick_runtime(
        &runtimes,
        need_str(p, "runtime")?,
        super::ios_family(dt.form_factor),
        dt.form_factor,
        Some(&dt.identifier),
    )?
    .clone();
    let want = Want {
        name: str_param(p, "name").map_or_else(|| reg::default_name(&dt.name, &rt.name), str::to_owned),
        device_type: dt.identifier,
        runtime: rt.identifier,
        runtime_build: rt.build,
        set,
        profile,
        rebuild,
        keep,
    };
    ensure_in(&Service::of(s)?, &state, &want, p)
}

/// The golden a `golden_ensure` asks for, its names resolved.
struct Want {
    name: String,
    device_type: String,
    runtime: String,
    runtime_build: String,
    set: Option<String>,
    profile: Option<&'static str>,
    rebuild: bool,
    /// `on_unsettled: "keep"`.
    keep: bool,
}

/// [`ensure`] on `devices`, under the build lock in `state`, which every way out frees.
fn ensure_in(devices: &dyn Devices, state: &Path, want: &Want, p: &Value) -> Result<Value, String> {
    let _building = reg::hold_build(state, lock_deadline(), &crate::progress::call_canceled)?;
    let now = reg::read(state)?;
    let judge = |g: &Golden| reg::validity(g, devices.is_off(&g.udid).is_some(), Some(&want.runtime_build));
    match reg::ensure(&now, want.set.as_deref(), &want.device_type, &want.runtime, want.profile, want.rebuild, judge) {
        Ensure::Use(g) => Ok(json!({"golden": golden_json(&g, &Validity::Valid), "built": false})),
        Ensure::Settle(g) => settle_again(devices, state, want, p, g),
        Ensure::Build { stale } => build(devices, state, want, p, stale),
    }
}

/// A golden's boot that ended without one: why, and whether this call had booted the device.
struct Failed {
    why: String,
    launched: bool,
}

impl Failed {
    /// The call's error: a canceled one starts with [`crate::settle::CANCELED`]. `undone` is what
    /// became of the device.
    fn error(&self, what: &str, start: Instant, undone: &str) -> String {
        let after = round(start.elapsed().as_secs_f64());
        if self.why.starts_with(crate::settle::CANCELED) {
            return format!("{}; {what} stopped after {after} s; {undone}", self.why);
        }
        if crate::progress::call_canceled() {
            return format!("{}: {what} stopped after {after} s ({}); {undone}", crate::settle::CANCELED, self.why);
        }
        format!("{what} failed after {after} s: {}; {undone}", self.why)
    }
}

/// Boots `udid` until it settles, then shuts it down, and returns the boot's timings. One that
/// didn't settle in time is a failure (its data may still be mid-migration) unless `keep`.
fn boot_once(devices: &dyn Devices, udid: &str, p: &Value, keep: bool) -> Result<Value, Failed> {
    let launched = Cell::new(false);
    let run = || {
        let timed = devices.boot(udid, p, &launched)?;
        if !launched.get() {
            return Err("another call booted the device meanwhile".to_owned());
        }
        if timed["settled"] != json!(true) && !keep {
            return Err(format!(
                "the golden booted but didn't settle ({}); raise settle_timeout_s on a busy host, or settle_cpu_pct where that \
                 load is the device's steady state, or keep it with on_unsettled `keep`",
                settle_error(&timed)
            ));
        }
        if crate::progress::call_canceled() {
            return Err(format!("{} after the boot", crate::settle::CANCELED));
        }
        // A step too: a cancel doesn't wait for it, and what undoes the golden then comes after it.
        let id = udid.to_owned();
        let down = step(devices, udid, move |devices| devices.shut_down(&id))?;
        down.wait_unless_canceled(crate::undo::answer_by(Platform::Ios)).unwrap_or_else(|| {
            Err(if crate::progress::call_canceled() {
                format!("{} while it was shut down", crate::settle::CANCELED)
            } else {
                "it didn't shut down in time".to_owned()
            })
        })?;
        Ok(timed)
    };
    run().map_err(|why| Failed { why, launched: launched.get() })
}

fn settle_error(timed: &Value) -> &str {
    timed["settle_error"].as_str().unwrap_or("it didn't settle")
}

/// What a golden's record says of its boot: settled, or its last load.
fn note_settled(g: &mut Golden, timed: &Value) {
    g.settled = timed["settled"] == json!(true);
    g.unsettled = (!g.settled).then(|| {
        let read = serde_json::from_value(timed.clone());
        read.unwrap_or_else(|_| reg::Unsettled { settle_error: settle_error(timed).to_owned(), ..Default::default() })
    });
}

/// A golden kept unsettled (#6023), booted again until it settles: no new device and no first
/// boot. One that still doesn't stays, its record saying the new load; that is an error unless the
/// call keeps unsettled goldens. No clone of it runs meanwhile.
fn settle_again(devices: &dyn Devices, state: &Path, want: &Want, p: &Value, mut g: Golden) -> Result<Value, String> {
    let _held = reg::hold_exclusive(state, &g.udid, lock_deadline(), &crate::progress::call_canceled)?;
    if devices.is_off(&g.udid) != Some(true) {
        return Err(format!("the golden {} ({}) is running; shut it down before it is settled again", g.name, g.udid));
    }
    let what = format!("settling the kept golden {} ({}) again", g.name, g.udid);
    let start = Instant::now();
    let boot = boot_once(devices, &g.udid, p, true).map_err(|failed| {
        let (id, launched) = (g.udid.clone(), failed.launched);
        let left = match undone(devices, &g.udid, move |devices| stop_ours(devices, &id, launched)) {
            Ok(()) => "it is shut down and still kept, unsettled".to_owned(),
            Err(why) => why,
        };
        failed.error(&what, start, &left)
    })?;
    note_settled(&mut g, &boot);
    reg::update(state, |r| r.record(g.clone())).map_err(|e| format!("{what} was done but recording it failed: {e}"))?;
    if !g.settled && !want.keep {
        return Err(format!(
            "{what} failed: {}; it is still kept, unsettled: `rebuild` makes a new one, deleting the device forgets it",
            settle_error(&boot)
        ));
    }
    Ok(json!({"golden": golden_json(&g, &Validity::Valid), "built": false, "settled_again": g.settled,
        "build_s": round(start.elapsed().as_secs_f64()), "boot": boot}))
}

/// A new golden, in place of the `stale` one if there is one.
fn build(devices: &dyn Devices, state: &Path, want: &Want, p: &Value, stale: Option<(Golden, Validity)>) -> Result<Value, String> {
    // The golden this one replaces stays, record and device, until the new one has settled and
    // shut down: a failed build leaves the old golden usable.
    if let Some((old, _)) = &stale
        && devices.is_off(&old.udid) == Some(false)
    {
        return Err(format!("the golden {} ({}) is running; shut it down before it is rebuilt", old.name, old.udid));
    }
    // An unsettled golden never takes a settled one's place.
    let settled = stale.as_ref().filter(|(old, why)| old.settled && *why == Validity::Valid).map(|(old, _)| old);
    let start = Instant::now();
    let udid = devices.create(&want.name, &want.device_type, &want.runtime)?;
    let boot = boot_once(devices, &udid, p, want.keep).and_then(|boot| match settled {
        Some(old) if boot["settled"] != json!(true) => Err(Failed {
            why: format!(
                "it didn't settle ({}), and the golden it was to replace, {} ({}), did: that one stays",
                settle_error(&boot),
                old.name,
                old.udid
            ),
            launched: true,
        }),
        _ => Ok(boot),
    });
    let boot = boot.map_err(|failed| {
        failed.error(&format!("building the golden {} ({udid})", want.name), start, &discard(devices, &udid, failed.launched))
    })?;
    let created_unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut g = Golden {
        udid: udid.clone(),
        name: want.name.clone(),
        device_type: want.device_type.clone(),
        runtime: want.runtime.clone(),
        runtime_build: want.runtime_build.clone(),
        xcode: xcode_label(),
        created_unix,
        set: want.set.clone(),
        profile: want.profile.map(str::to_owned),
        settled: true,
        unsettled: None,
    };
    note_settled(&mut g, &boot);
    // No clone of the old golden may be in flight while it is swapped out.
    let held_old = match &stale {
        Some((old, _)) => match reg::hold_exclusive(state, &old.udid, lock_deadline(), &crate::progress::call_canceled) {
            Ok(f) => Some(f),
            Err(e) => {
                return Err(format!(
                    "built the golden {udid} but couldn't replace the old one: {e}; the old golden is kept; {}",
                    discard(devices, &udid, true)
                ));
            }
        },
        None => None,
    };
    if let Err(e) = reg::update(state, |r| r.record(g.clone())) {
        let undone = discard(devices, &udid, true);
        return Err(format!("built the golden {udid} but recording it failed: {e}; the old golden is kept; {undone}"));
    }
    let replaced = stale.map(|(old, why)| {
        let mut r = json!({"udid": old.udid, "runtime_build": old.runtime_build, "why": why.reason().unwrap_or_else(|| "rebuild".into())});
        // The record is already the new golden's: a device that can't be deleted is only left over.
        if devices.is_off(&old.udid).is_some()
            && let Err(e) = devices.delete(&old.udid)
        {
            r["delete_error"] = json!(format!("deleting the old golden's device {} failed ({e}); delete it by hand", old.udid));
        }
        r
    });
    drop(held_old);
    let mut out = json!({"golden": golden_json(&g, &Validity::Valid), "built": true, "build_s": round(start.elapsed().as_secs_f64()),
        "boot": boot});
    if let Some(r) = replaced {
        out["replaced"] = r;
    }
    Ok(out)
}

/// `boot_many`'s `count`: how many clones `clone_from` makes (1 to 100).
fn count(p: &Value) -> Result<usize, String> {
    match p.get("count") {
        None | Some(Value::Null) => Err("`clone_from` needs `count`: how many clones to make and boot".into()),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| "count must be a whole number from 1 to 100".into()),
    }
}

/// `boot_many {clone_from, count}`'s planned clones (#2733): `count` clones of a golden, named
/// and reserved before the boot and each made by the boot worker that boots it, just before its
/// boot ([`ClonePlan::make`]), so the first device boots after one clone, not after all of them.
/// The golden's naming lock and its (shared) clone lock are kept until every name has been tried,
/// then released; whatever is left of them goes when the plan does.
pub(crate) struct ClonePlan {
    golden_udid: String,
    golden_name: String,
    runtime_id: String,
    unsettled: Option<String>,
    form_factor: Option<sim_core::form_factor::FormFactor>,
    slots: std::sync::Mutex<Slots>,
    locks: std::sync::Mutex<Option<(sim_core::hostfs::Unlocking, sim_core::hostfs::Unlocking)>>,
}

impl ClonePlan {
    fn slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The reserved names, in boot order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.slots().names().to_vec()
    }

    /// Whether `name` is one of this plan's clones.
    pub(crate) fn planned(&self, name: &str) -> bool {
        self.slots().planned(name)
    }

    /// The golden's form factor, which each clone has.
    pub(crate) fn form_factor(&self) -> Option<sim_core::form_factor::FormFactor> {
        self.form_factor
    }

    /// What `boot_many` says of a golden kept though it never settled.
    pub(crate) fn warning(&self) -> Option<&str> {
        self.unsettled.as_deref()
    }

    /// The golden's runtime, which each clone has.
    pub(crate) fn runtime_id(&self) -> &str {
        &self.runtime_id
    }

    /// Records `name`'s outcome, releasing the golden's locks once every name has been tried.
    fn record(&self, name: &str, outcome: Outcome) {
        if self.slots().record(name, outcome) {
            self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        }
    }

    /// Makes `name`'s clone in `ctx` (a boot worker's own connection): the device to boot, or why
    /// the clone failed.
    pub(crate) fn make(&self, ctx: &Context, name: &str) -> Result<Device, String> {
        let t = Instant::now();
        let made = ctx.device(&self.golden_udid).map_err(err).and_then(|g| super::clone_isolation::clone(ctx, &g, name)).map(|(d, _)| d);
        match made {
            Ok(d) => {
                self.record(name, Outcome::Made { udid: d.info().udid, clone_s: round(t.elapsed().as_secs_f64()) });
                Ok(d)
            }
            Err(e) => {
                let why = format!("cloning {} as {name} failed: {e}", self.golden_name);
                self.record(name, Outcome::Failed(why.clone()));
                Err(why)
            }
        }
    }

    /// `name` won't be cloned: its boot never started (canceled, or refused before its turn).
    pub(crate) fn skip(&self, name: &str) {
        self.record(name, Outcome::Skipped);
    }

    /// The clone made as `name`.
    pub(crate) fn udid_of(&self, name: &str) -> Option<String> {
        self.slots().made().into_iter().find(|(n, ..)| *n == name).map(|(_, udid, _)| udid.to_owned())
    }

    /// `cloned`: each clone made, `{device, name, clone_s}`, in boot order.
    pub(crate) fn cloned(&self) -> Vec<Value> {
        self.slots().made().into_iter().map(|(name, udid, clone_s)| json!({"device": udid, "name": name, "clone_s": clone_s})).collect()
    }
}

/// `boot_many {clone_from, count}`'s plan: `count` clones of the golden `clone_from` names, in
/// the call's set, named `<golden> clone <n>` with the lowest free `n`s, each made in its boot
/// slot. `None` when the call has no `clone_from`. The golden must be recorded, valid and shut
/// down, and the call must not also name `devices`.
pub(crate) fn clones_for_boot(s: &mut Session, p: &Value) -> Result<Option<std::sync::Arc<ClonePlan>>, String> {
    let Some(query) = str_param(p, "clone_from") else { return Ok(None) };
    if p.get("devices").is_some_and(|d| !d.is_null()) {
        return Err("give `devices` or `clone_from`, not both".into());
    }
    let n = count(p)?;
    let state = state()?;
    let r = reg::read(&state)?;
    let ctx = s.ctx()?;
    let (golden_dev, info) = ctx.resolve(query).map_err(err)?;
    let g = r
        .by_udid(&info.udid)
        .ok_or_else(|| format!("{} ({}) isn't a golden: make one with `golden_ensure {{device_type, runtime}}`", info.name, info.udid))?;
    let runtimes = ctx.runtimes().map_err(err)?;
    if let Some(why) = judge(ctx, &runtimes, g).reason() {
        return Err(format!("the golden {} can't be cloned: {why}", g.name));
    }
    if golden_dev.state() != DeviceState::Shutdown {
        return Err(format!("the golden {} must be shut down to clone it", g.name));
    }
    // Names are picked under the naming lock, which is kept until every clone has been made (or
    // tried): shared clone locks overlap, so two calls would otherwise both pick `clone 1`.
    let naming = reg::hold_names(&state, &g.udid, lock_deadline(), &crate::progress::call_canceled)?;
    let held = reg::hold_for_clone(&state, &g.udid)?;
    let taken: Vec<String> = ctx.devices().map_err(err)?.iter().map(|d| d.info().name).collect();
    let names = reg::clone_names(&g.name, n, taken.iter().map(String::as_str));
    Ok(Some(std::sync::Arc::new(ClonePlan {
        golden_udid: g.udid.clone(),
        golden_name: g.name.clone(),
        runtime_id: info.runtime_id,
        unsettled: unsettled_warning(g),
        form_factor: info.form_factor,
        slots: std::sync::Mutex::new(Slots::new(names)),
        locks: std::sync::Mutex::new(Some((naming, held))),
    })))
}

/// The warning a clone of `g` comes with when `g` was kept unsettled (#6023).
fn unsettled_warning(g: &Golden) -> Option<String> {
    if g.settled {
        return None;
    }
    let why = g.unsettled.as_ref().map(|u| format!(" ({})", u.settle_error)).unwrap_or_default();
    Some(format!(
        "the golden {} was kept though it never settled{why}: its clones may still be finishing its first boot's work; \
         `golden_ensure` tries again to settle it",
        g.name
    ))
}

/// Deletes the clones `plan` made but those in `keep`, when the boot that was to use them failed as a
/// whole or was canceled. What it did; `None` when there were none, but for a boot that keeps none.
pub(crate) fn discard_clones(s: &mut Session, plan: &ClonePlan, keep: &[String]) -> Option<String> {
    let made = made_but(plan, keep)?;
    Some(match Service::of(s) {
        Ok(devices) => discard_made(&devices, &made),
        Err(e) => format!("the clones it made couldn't be reached to delete them ({e})"),
    })
}

/// The clones `plan` made but those in `keep`; `None` when all of them are kept.
fn made_but(plan: &ClonePlan, keep: &[String]) -> Option<Vec<String>> {
    let made: Vec<String> = plan.slots().made().into_iter().map(|(_, udid, _)| udid.to_owned()).filter(|u| !keep.contains(u)).collect();
    (!made.is_empty() || keep.is_empty()).then_some(made)
}

/// Shuts down and deletes the clones `made`, but those that are gone already, all at once, each as a [`step`]
/// of its undo; what became of them by the time the call answers.
fn discard_made(devices: &dyn Devices, made: &[String]) -> String {
    let until = crate::undo::answer_by(Platform::Ios);
    let begun: Vec<_> = made
        .iter()
        .map(|udid| {
            let id = udid.clone();
            (udid, step(devices, udid, move |devices| Ok(devices.is_off(&id).map(|_| discard_here(devices, &id, true)))))
        })
        .collect();
    let outcomes: Vec<String> = begun
        .into_iter()
        .filter_map(|(udid, step)| match step.map(|step| step.wait(until)) {
            Ok(Some(Ok(outcome))) => outcome,
            Ok(Some(Err(why))) => Some(format!("{KEPT}: {udid}: {why}")),
            Ok(None) => Some(goes_on(udid)),
            Err(theirs) => Some(theirs),
        })
        .collect();
    clones_discarded(&outcomes, made.len())
}

/// What [`discard_clones`] says, from the [`discard`] outcome of each clone that was there: how many went,
/// and each one kept, and why.
fn clones_discarded(outcomes: &[String], made: usize) -> String {
    let gone = outcomes.iter().filter(|o| *o == "the device was deleted").count();
    let mut said = format!("{gone} of the {made} clones it made were deleted");
    for kept in outcomes.iter().filter(|o| o.starts_with(KEPT)) {
        said.push_str("; ");
        said.push_str(kept);
    }
    said
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_clone_whose_boot_call_is_still_outstanding_is_kept_not_deleted() {
        static W: Watchdog = Watchdog::new();
        assert_eq!(kept_mid_boot("C-1", &W), None, "nothing outstanding: deleted as before");
        // A boot of C-1 abandoned at its deadline, still blocked in the service.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let r = W.within("svc", &boot_watch::boot_call("C-1"), boot_watch::IfStuck::Refuse, Duration::from_millis(10), move || {
            blocked.recv().ok();
        });
        assert_eq!(r, Err(boot_watch::Overran::Deadline));
        let kept = kept_mid_boot("C-1", &W).expect("kept while its boot is outstanding");
        assert!(kept.starts_with(KEPT) && kept.contains("simee delete C-1") && kept.contains("still stuck"), "{kept}");
        assert_eq!(kept_mid_boot("C-2", &W), None, "only the clone whose boot is outstanding");
        let said = clones_discarded(&["the device was deleted".into(), kept], 2);
        assert!(said.starts_with("1 of the 2 clones it made were deleted; kept: C-1"), "{said}");
        // Once the service answers, the clone can go.
        release.send(()).expect("release");
        let end = Instant::now() + Duration::from_secs(5);
        while kept_mid_boot("C-1", &W).is_some() {
            assert!(Instant::now() < end, "the boot call never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn boot_many_with_an_unreadable_registry_names_the_file() {
        let dir = sim_core::scratch::Scratch::new("simee-golden-bm");
        std::fs::create_dir_all(&dir).expect("dir");
        let devices = [("A-1".to_owned(), "farm".to_owned())];
        assert!(refuse_goldens_in(Some(&dir), &devices).is_ok(), "no file: no goldens");
        assert!(refuse_goldens_in(None, &devices).is_ok());
        std::fs::write(reg::path(&dir), b"{torn").expect("write");
        let e = refuse_goldens_in(Some(&dir), &devices).expect_err("unreadable");
        assert!(e.contains(reg::FILE), "{e}");
        std::fs::write(reg::path(&dir), br#"{"schema_version": 9, "goldens": []}"#).expect("write");
        assert!(refuse_goldens_in(Some(&dir), &devices).expect_err("newer").contains(reg::FILE));
    }

    #[test]
    fn the_goldens_boot_takes_only_settle_timeout_and_profile_options() {
        let p = json!({"device_type": "iPhone 17", "runtime": "iOS 27.2", "timeout_s": 600, "settle_timeout_s": 900,
            "settle_cpu_pct": 20, "shaped": true, "env": {"A": "1"}, "settle": false});
        assert_eq!(boot_params(&p), json!({"settle": true, "timeout_s": 600, "settle_timeout_s": 900, "settle_cpu_pct": 20}));
        // The recipe (#2736): the one boot runs with the profile asked for.
        let slim = json!({"device_type": "iPhone 17", "runtime": "iOS 27.2", "profile": "slim", "shaped": true});
        assert_eq!(boot_params(&slim), json!({"settle": true, "profile": "slim"}));
        assert_eq!(recipe(&slim), Ok(Some("slim")));
        assert_eq!(recipe(&json!({"profile": null})), Ok(None));
        assert_eq!(recipe(&json!({"profile": "tiny"})), Err("unknown profile `tiny` (slim, slim-wallpaper, automobile)".into()));
        let text = options_text(&slim).expect("options");
        assert!(text.contains("name: \"slim\""), "{text}");
    }

    /// Simulators by UDID, on or off, whose boots come up at once and settle or never do. The
    /// settle wait is the real one, on [`never_quiet`](crate::settle::testing::never_quiet)'s tree.
    #[derive(Clone, Default)]
    struct Fake {
        on: Arc<Mutex<BTreeMap<String, bool>>>,
        log: Arc<Mutex<Vec<String>>>,
        settles: Arc<AtomicBool>,
        /// A shutdown takes until this ends, and `go_on` tells it.
        slow: Arc<Mutex<bool>>,
        go_on: Arc<std::sync::Condvar>,
        /// Another call boots the device just before this one would.
        taken: bool,
    }

    impl Fake {
        const EVERY: Duration = Duration::from_millis(400);

        fn did(&self, what: &str, udid: &str) {
            self.log.lock().expect("log").push(format!("{what} {udid}"));
        }

        fn log(&self) -> Vec<String> {
            std::mem::take(&mut self.log.lock().expect("log"))
        }
    }

    impl Devices for Fake {
        fn create(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
            let mut on = self.on.lock().expect("on");
            let udid = format!("U-{}", on.len() + 1);
            on.insert(udid.clone(), false);
            self.did("create", &udid);
            Ok(udid)
        }

        fn boot(&self, udid: &str, p: &Value, launched: &Cell<bool>) -> Result<Value, String> {
            if !self.taken {
                crate::progress::launching()?;
                launched.set(true);
            }
            self.on.lock().expect("on").insert(udid.to_owned(), true);
            self.did("boot", udid);
            if self.settles.load(Ordering::SeqCst) {
                return Ok(json!({"settled": true, "settle_s": 1.0}));
            }
            let timeout = Duration::from_millis(p["settle_timeout_ms"].as_u64().unwrap_or(600_000));
            let settled = crate::settle::testing::beside_busy(Self::EVERY, timeout).finish(&crate::progress::call_canceled)?;
            let rule = crate::settle::Rule::default();
            if settled.canceled {
                return Err(settled.canceled_after(rule, 1.0, 3.0));
            }
            let mut r = json!({});
            crate::settle::put_unsettled(&mut r, &settled.settler, rule, timeout);
            crate::settle::put_load(&mut r, &settled.settler);
            Ok(r)
        }

        fn is_off(&self, udid: &str) -> Option<bool> {
            self.on.lock().expect("on").get(udid).map(|on| !on)
        }

        fn shut_down(&self, udid: &str) -> Result<(), String> {
            assert!(!crate::progress::call_canceled(), "a canceled call's shutdown must run");
            let slow = self.slow.lock().expect("slow");
            if *slow {
                self.did("shutting down", udid);
                drop(self.go_on.wait_while(slow, |slow| *slow).expect("slow"));
            }
            self.on.lock().expect("on").insert(udid.to_owned(), false);
            self.did("shutdown", udid);
            Ok(())
        }

        fn delete(&self, udid: &str) -> Result<(), String> {
            self.on.lock().expect("on").remove(udid);
            self.did("delete", udid);
            Ok(())
        }

        fn stuck(&self, _: &str) -> Option<String> {
            None
        }

        fn apart(&self) -> Apart {
            let devices = self.clone();
            Box::new(move |f| {
                f(&devices);
                Ok(())
            })
        }
    }

    fn want(keep: bool) -> Want {
        Want {
            name: "golden".into(),
            device_type: "phone".into(),
            runtime: "ios".into(),
            runtime_build: "1".into(),
            set: None,
            profile: None,
            rebuild: false,
            keep,
        }
    }

    fn state_dir(tag: &str) -> sim_core::scratch::Scratch {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-golden-{tag}"));
        // A lease table of its own too: other tests' devices have the same UDIDs.
        let table = sim_core::device_lease_store::Store::new(dir.join("leases"));
        crate::lease::use_table_in_test(Some(Box::leak(Box::new(table))));
        dir
    }

    /// Nobody holds the build lock in `state`.
    fn assert_lock_free(state: &Path) {
        drop(reg::hold_build(state, Instant::now(), &|| false).expect("the build lock is free"));
    }

    /// Waits until `fake` has booted a device, and a little into its settle wait.
    fn settling(fake: &Fake) {
        let end = Instant::now() + Duration::from_secs(10);
        while !fake.log.lock().expect("log").iter().any(|l| l.starts_with("boot")) {
            assert!(Instant::now() < end, "nothing booted");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    /// One sample interval, and slack for a loaded host: nowhere near the wait's 600 s.
    fn within_a_sample(canceled: Instant) {
        assert!(canceled.elapsed() < Fake::EVERY + Duration::from_secs(5), "{:?} after the cancel", canceled.elapsed());
    }

    #[test]
    fn a_golden_canceled_while_it_settles_stops_within_a_sample_and_frees_everything() {
        let (state, fake) = (state_dir("canceled"), Fake::default());
        let at = Arc::new(Mutex::new(None::<Instant>));
        let seen = at.clone();
        let hooks = crate::CallHooks { canceled: Box::new(move || seen.lock().expect("at").is_some()), progress: Box::new(|_| {}) };
        let e = std::thread::scope(|scope| {
            scope.spawn(|| {
                settling(&fake);
                *at.lock().expect("at") = Some(Instant::now());
            });
            crate::with_call_hooks(hooks, || ensure_in(&fake, &state, &want(false), &json!({}))).expect_err("canceled")
        });
        within_a_sample(at.lock().expect("at").expect("canceled"));
        assert!(e.starts_with("canceled while it settled (") && e.contains("it had booted in 1 s and settled for 2 s"), "{e}");
        assert!(e.contains("building the golden golden (U-1) stopped after ") && e.ends_with("the device was deleted"), "{e}");
        assert_eq!(fake.log(), ["create U-1", "boot U-1", "shutdown U-1", "delete U-1"]);
        assert!(reg::read(&state).expect("registry").goldens.is_empty());
        assert_lock_free(&state);
    }

    #[cfg(unix)]
    #[test]
    fn a_golden_whose_client_goes_while_it_settles_is_canceled_too() {
        use std::io::Write as _;
        let (state, fake) = (state_dir("dropped"), Fake::default());
        let (mut client, server) = std::os::unix::net::UnixStream::pair().expect("a pair");
        let answer = Mutex::new(None);
        std::thread::scope(|scope| {
            let served = scope.spawn(|| {
                crate::serve_waiting(server, |method, p| {
                    assert_eq!(method, "golden_ensure");
                    let r = ensure_in(&fake, &state, &want(false), p);
                    *answer.lock().expect("answer") = Some(r.clone());
                    r
                });
            });
            client.write_all(b"{\"id\": 1, \"method\": \"golden_ensure\", \"params\": {}}\n").expect("sends");
            settling(&fake);
            // Done sending is not gone.
            client.shutdown(std::net::Shutdown::Write).expect("half-closes");
            std::thread::sleep(Fake::EVERY * 2);
            assert!(answer.lock().expect("answer").is_none(), "its client still waits");
            let gone = Instant::now();
            drop(client);
            served.join().expect("no panic");
            within_a_sample(gone);
        });
        let e = answer.lock().expect("answer").take().expect("answered").expect_err("canceled");
        assert!(e.starts_with("canceled while it settled (") && e.ends_with("the device was deleted"), "{e}");
        assert_eq!(fake.log(), ["create U-1", "boot U-1", "shutdown U-1", "delete U-1"]);
        assert_lock_free(&state);
    }

    #[test]
    fn a_device_another_call_booted_is_left_running() {
        let (state, fake) = (state_dir("taken"), Fake { taken: true, settles: Arc::new(true.into()), ..Fake::default() });
        let e = ensure_in(&fake, &state, &want(true), &json!({})).expect_err("not ours");
        assert!(e.contains("another call booted the device") && e.ends_with("so it was left as it is"), "{e}");
        assert_eq!(fake.log(), ["create U-1", "boot U-1"]);
        assert_eq!(fake.is_off("U-1"), Some(false));
        assert_lock_free(&state);
    }

    #[test]
    fn a_golden_that_does_not_settle_is_deleted_unless_it_is_to_be_kept() {
        let (state, fake) = (state_dir("unsettled"), Fake::default());
        let p = json!({"settle_timeout_ms": 500});
        let e = ensure_in(&fake, &state, &want(false), &p).expect_err("unsettled");
        assert!(
            e.contains("the busiest process was diagnosticd (pid 120, 41 % of a core)") && e.ends_with("the device was deleted"),
            "{e}"
        );
        assert_eq!(fake.log(), ["create U-1", "boot U-1", "shutdown U-1", "delete U-1"]);
        assert!(reg::read(&state).expect("registry").goldens.is_empty());
        // Kept: shut down and recorded with its load, and a clone's warning says so.
        let r = ensure_in(&fake, &state, &want(true), &p).expect("kept");
        assert_eq!((&r["built"], &r["golden"]["settled"], &r["golden"]["valid"]), (&json!(true), &json!(false), &json!(true)), "{r}");
        assert_eq!(r["golden"]["unsettled"]["busiest"][0]["name"], "diagnosticd", "{r}");
        assert_eq!((r["boot"]["settled"].as_bool(), r["boot"]["procs"].as_u64()), (Some(false), Some(4)), "{r}");
        assert_eq!(fake.log(), ["create U-1", "boot U-1", "shutdown U-1"]);
        let kept = reg::read(&state).expect("registry").goldens.remove(0);
        assert!(!kept.settled && kept.unsettled.as_ref().is_some_and(|u| u.cpu_pct.is_some_and(|c| c > 50.0)), "{kept:?}");
        let warning = unsettled_warning(&kept).expect("a warning");
        assert!(warning.contains("never settled") && warning.contains("diagnosticd"), "{warning}");
        // Asked for again, its device boots again: no new one. Still busy, it stays, and that is an error.
        let e = ensure_in(&fake, &state, &want(false), &p).expect_err("still unsettled");
        assert!(e.contains("diagnosticd") && e.contains("it is still kept"), "{e}");
        assert_eq!(fake.log(), ["boot U-1", "shutdown U-1"]);
        assert!(!reg::read(&state).expect("registry").goldens[0].settled);
        // Quiet now: settled, and used as it is from then on.
        fake.settles.store(true, Ordering::SeqCst);
        let r = ensure_in(&fake, &state, &want(false), &p).expect("settled");
        assert_eq!((&r["built"], &r["settled_again"], &r["golden"]["settled"]), (&json!(false), &json!(true), &json!(true)), "{r}");
        assert_eq!((&r["golden"]["udid"], fake.log()), (&json!("U-1"), vec!["boot U-1".to_owned(), "shutdown U-1".to_owned()]));
        let g = reg::read(&state).expect("registry").goldens.remove(0);
        assert_eq!((g.settled, unsettled_warning(&g)), (true, None));
        assert_eq!(ensure_in(&fake, &state, &want(false), &p).expect("used")["built"], false);
        assert!(fake.log().is_empty());
        assert_lock_free(&state);
    }

    #[test]
    fn an_unsettled_rebuild_never_replaces_a_settled_golden() {
        let (state, fake) = (state_dir("rebuild"), Fake { settles: Arc::new(true.into()), ..Fake::default() });
        ensure_in(&fake, &state, &want(false), &json!({})).expect("built");
        fake.settles.store(false, Ordering::SeqCst);
        fake.log();
        let again = Want { rebuild: true, ..want(true) };
        let p = json!({"settle_timeout_ms": 500});
        let e = ensure_in(&fake, &state, &again, &p).expect_err("not kept");
        assert!(e.contains("golden (U-1), did: that one stays") && e.ends_with("the device was deleted"), "{e}");
        assert_eq!(fake.log(), ["create U-2", "boot U-2", "shutdown U-2", "delete U-2"]);
        let goldens = reg::read(&state).expect("registry").goldens;
        assert_eq!((goldens.len(), goldens[0].udid.as_str(), goldens[0].settled), (1, "U-1", true));
        assert_lock_free(&state);
    }

    #[test]
    fn a_canceled_boot_of_clones_deletes_those_it_does_not_keep() {
        let names = ["c 1", "c 2", "c 3", "c 4"].map(str::to_owned);
        let plan = ClonePlan {
            golden_udid: "G".into(),
            golden_name: "c".into(),
            runtime_id: "r".into(),
            unsettled: None,
            form_factor: None,
            slots: Mutex::new(Slots::new(names.to_vec())),
            locks: Mutex::new(None),
        };
        let fake = Fake::default();
        // The first runs and is kept, the second runs, the third was made as the call was canceled.
        for (n, on) in [(1, true), (2, true), (3, false)] {
            plan.record(&names[n - 1], Outcome::Made { udid: format!("clone-{n}"), clone_s: 1.0 });
            fake.on.lock().expect("on").insert(format!("clone-{n}"), on);
        }
        plan.skip(&names[3]);
        assert_eq!(plan.udid_of("c 2").as_deref(), Some("clone-2"));
        let keep = ["clone-1".to_owned()];
        let made = made_but(&plan, &keep).expect("two to delete");
        assert_eq!(discard_made(&fake, &made), "2 of the 2 clones it made were deleted");
        let mut log = fake.log();
        log.sort();
        assert_eq!(log, ["delete clone-2", "delete clone-3", "shutdown clone-2"]);
        assert_eq!(fake.is_off("clone-1"), Some(false), "kept");
        assert_eq!(made_but(&plan, &[1, 2, 3].map(|n| format!("clone-{n}"))), None, "nothing to say");
    }

    /// Runs `call`, canceled once `fake` began a shutdown that takes until the call has answered: its answer,
    /// which comes in time, and what `fake` did after it.
    fn slow_to_go(fake: &Fake, udid: &str, call: impl FnOnce() -> String) -> (String, Vec<String>) {
        *fake.slow.lock().expect("slow") = true;
        crate::undo::TEST_LIMIT.set(Some(Duration::from_millis(300)));
        let theirs = fake.clone();
        let begun = move || theirs.log.lock().expect("log").iter().any(|l| l.starts_with("shutting down"));
        let since = Instant::now();
        let said = {
            let _call = crate::undo::in_call();
            crate::with_call_hooks(crate::CallHooks { canceled: Box::new(begun), progress: Box::new(|_| {}) }, call)
        };
        assert!(since.elapsed() < Duration::from_secs(8), "{:?}", since.elapsed());
        assert!(crate::undo::refuse(Platform::Ios, udid).is_err(), "nobody boots it meanwhile: {said}");
        fake.log();
        *fake.slow.lock().expect("slow") = false;
        fake.go_on.notify_all();
        while crate::undo::refuse(Platform::Ios, udid).is_err() {
            assert!(since.elapsed() < Duration::from_secs(30), "never given up");
            std::thread::sleep(Duration::from_millis(5));
        }
        (said, fake.log())
    }

    #[test]
    fn clones_that_take_long_to_delete_are_named_in_time_and_deleted_after() {
        let (_state, fake) = (state_dir("late"), Fake::default());
        fake.on.lock().expect("on").extend([("late-1".to_owned(), true), ("late-2".to_owned(), false)]);
        let (said, after) = slow_to_go(&fake, "late-1", || {
            let deadline = Instant::now() + Duration::from_secs(5);
            // Canceled from the start, as its boot was.
            fake.did("shutting down", "the boot's");
            while !crate::progress::call_canceled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            discard_made(&fake, &["late-1", "late-2"].map(str::to_owned))
        });
        assert!(said.starts_with("1 of the 2 clones it made were deleted; ") && said.contains("late-1 is still being"), "{said}");
        assert_eq!(after, ["shutdown late-1", "delete late-1"]);
    }

    #[test]
    fn a_golden_canceled_while_it_shuts_down_answers_in_time_and_is_deleted_after() {
        let (state, fake) = (state_dir("slow"), Fake { settles: Arc::new(true.into()), ..Fake::default() });
        let (said, after) = slow_to_go(&fake, "U-1", || ensure_in(&fake, &state, &want(false), &json!({})).expect_err("canceled"));
        assert!(said.starts_with("canceled while it was shut down") && said.contains("U-1 is still being shut down"), "{said}");
        assert_eq!(after, ["shutdown U-1", "delete U-1"]);
        assert!(reg::read(&state).expect("registry").goldens.is_empty());
        assert_lock_free(&state);
    }

    #[test]
    fn a_golden_another_owner_leased_meanwhile_is_kept_when_canceled() {
        let (state, fake) = (state_dir("leased"), Fake::default());
        let table = crate::lease::test_table();
        fake.on.lock().expect("on").extend((1..=6).map(|n| (format!("gone-{n}"), false)));
        let hooks = crate::CallHooks { canceled: Box::new(|| crate::lease::holder("u-7").is_some()), progress: Box::new(|_| {}) };
        let e = std::thread::scope(|scope| {
            scope.spawn(|| {
                settling(&fake);
                crate::lease::use_table_in_test(table);
                crate::lease::act_in_test("acquire", "u-7", "someone-else");
            });
            crate::with_call_hooks(hooks, || ensure_in(&fake, &state, &want(false), &json!({}))).expect_err("canceled")
        });
        assert!(e.ends_with("kept: `someone-else` holds its lease, so U-7 was left as it is"), "{e}");
        assert_eq!((fake.log(), fake.is_off("U-7")), (vec!["create U-7".to_owned(), "boot U-7".to_owned()], Some(false)));
        assert_lock_free(&state);
        crate::lease::act_in_test("release", "u-7", "someone-else");
    }

    #[test]
    fn a_kept_golden_survives_a_canceled_retry() {
        let (state, fake) = (state_dir("retry"), Fake::default());
        ensure_in(&fake, &state, &want(true), &json!({"settle_timeout_ms": 500})).expect("kept");
        fake.log();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let hooks = crate::CallHooks { canceled: Box::new(move || flag.load(Ordering::SeqCst)), progress: Box::new(|_| {}) };
        let e = std::thread::scope(|scope| {
            scope.spawn(|| {
                settling(&fake);
                cancel.store(true, Ordering::SeqCst);
            });
            crate::with_call_hooks(hooks, || ensure_in(&fake, &state, &want(false), &json!({}))).expect_err("canceled")
        });
        assert!(e.starts_with("canceled while it settled (") && e.ends_with("it is shut down and still kept, unsettled"), "{e}");
        assert_eq!(fake.log(), ["boot U-1", "shutdown U-1"]);
        assert!(!reg::read(&state).expect("registry").goldens[0].settled);
        assert_lock_free(&state);
    }

    #[test]
    fn on_unsettled_is_delete_or_keep() {
        assert_eq!(keep_unsettled(&json!({})), Ok(false));
        assert_eq!(keep_unsettled(&json!({"on_unsettled": "delete"})), Ok(false));
        assert_eq!(keep_unsettled(&json!({"on_unsettled": "keep"})), Ok(true));
        assert!(keep_unsettled(&json!({"on_unsettled": "x"})).is_err());
    }

    #[test]
    fn count_is_bounded() {
        assert!(count(&json!({})).expect_err("no count").contains("needs `count`"));
        assert_eq!(count(&json!({"count": 8})), Ok(8));
        for bad in [json!(0), json!(101), json!("4"), json!(-1)] {
            assert!(count(&json!({"count": bad})).is_err(), "{bad}");
        }
    }
}
