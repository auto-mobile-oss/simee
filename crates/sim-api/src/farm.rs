//! The farm (#207): `farm_status` and `farm_ceiling`, the ceiling every admission applies, and the
//! queue `admission: "wait"` boots take turns in. The state is `simee-host`'s
//! [`Farm`], kept in `<state dir>/farm`, so every simee process of one user
//! (a server, the CLI, `simee mcp`, the desktop) shares one queue and one ceiling.

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_host::admission::{Admission, Item, Profile, verdict_name};
use sim_host::farm::{Booting, Caps, Farm, MAX_CEILING, Pending, Queued, Running, Ticket};
use std::io;

use crate::methods::Session;
use crate::places::{self, Coming, Place};

pub const METHODS: &[&str] = &["farm_status", "farm_ceiling"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How many more phones of a platform `farm_status` asks admission about: its `headroom`
/// counts at most this many.
const HEADROOM_PROBE: usize = 64;

pub(crate) const NO_STATE: &str = "no state directory for the farm: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR";

/// Where the farm's state is: `<state dir>/farm`; `None` without a state directory (no queue,
/// no ceiling). Tests name their own directory, or have none.
pub(crate) fn farm(s: &Session) -> Option<Farm> {
    #[cfg(test)]
    {
        s.fake_farm_dir.as_ref().map(Farm::at)
    }
    #[cfg(not(test))]
    {
        let _ = s;
        crate::state_dir().map(|d| Farm::at(d.join("farm")))
    }
}

/// The places boots and sessions take for devices that don't run yet (#5922).
fn place_book(s: &Session) -> Option<Farm> {
    #[cfg(test)]
    {
        s.fake_state_dir.as_ref().map(|d| places::book(d))
    }
    #[cfg(not(test))]
    {
        let _ = s;
        crate::state_dir().map(|d| places::book(&d))
    }
}

/// The ceiling set for this host, if any. One that can't be read is none, said on stderr.
fn ceiling(s: &Session) -> Option<usize> {
    let farm = farm(s)?;
    farm.ceiling().unwrap_or_else(|e| {
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: the farm's ceiling in {} can't be read ({e}); judging without it", farm.dir().display()),
        );
        None
    })
}

/// The caps beside the ceiling. Ones that can't be read are none, said on stderr.
fn caps(s: &Session) -> Caps {
    let Some(farm) = farm(s) else { return Caps::default() };
    farm.caps().unwrap_or_else(|e| {
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: the farm's caps in {} can't be read ({e}); judging without them", farm.dir().display()),
        );
        Caps::default()
    })
}

/// The platform, form factor and vCPUs of each of `rows` (`running`'s), as the caps count them.
fn kinds(rows: &[Value]) -> Vec<Running> {
    rows.iter()
        .filter_map(|r| {
            let platform = match r["platform"].as_str()? {
                "android" => Platform::Android,
                "ios" => Platform::Ios,
                _ => return None,
            };
            let form_factor = r["form_factor"].as_str().and_then(|f| FormFactor::ALL.into_iter().find(|ff| ff.as_str() == f));
            let vcpus = r["vcpus"].as_u64().map(|n| n as u32);
            Some(Running { platform, form_factor, vcpus })
        })
        .collect()
}

/// The devices running on the host, as `devices_usage` labels them (every simulator and emulator
/// the host's process table shows, booting ones too, simee's or not); where the process table
/// can't be read (Linux), the Android devices simee runs. Without a wait: right after the sampler
/// started, a device's `cpu_pct` is null (no interval to rate yet), which admission can live with.
pub(crate) fn running(s: &mut Session) -> Vec<Value> {
    running_from(s, || sim_host::global().usage_now())
}

/// [`running`] for a report a person reads (`farm_status`): it waits (a few seconds at most) for
/// the sampler's second sample, so a device's `cpu_pct` is a rate and not null (#4209).
fn running_rated(s: &mut Session) -> Vec<Value> {
    running_from(s, || sim_host::global().usage())
}

/// The devices a test says run.
#[cfg(test)]
fn fake_running(s: &Session) -> Option<Vec<Value>> {
    #[cfg(unix)]
    if let Some(boots) = &s.fake_boots {
        return Some(boots.running());
    }
    s.fake_running.clone()
}

/// [`running`] over the usage report `report` reads.
fn running_from(s: &mut Session, report: impl FnOnce() -> sim_host::usage::Report) -> Vec<Value> {
    #[cfg(test)]
    if let Some(rows) = fake_running(s) {
        return rows;
    }
    let report = report();
    if report.available {
        let rows = crate::usage::labeled(s, &report).unwrap_or_default();
        let android = s.android.backend();
        return rows["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let mut row = json!({"id": r["id"], "name": r["name"], "platform": r["platform"], "form_factor": r["form_factor"],
                    "kind": r["kind"], "cpu_pct": r["cpu_pct"], "footprint_bytes": r["footprint_bytes"]});
                if r["platform"] == "android" {
                    row["vcpus"] = json!(r["id"].as_str().and_then(|avd| android.vcpus(avd)));
                }
                row
            })
            .collect();
    }
    let android = s.android.backend();
    android
        .devices()
        .into_iter()
        .filter(|d| matches!(d.state, DeviceState::Booted | DeviceState::Booting))
        .map(|d| json!({"id": d.udid, "name": d.name, "platform": d.platform, "form_factor": d.form_factor, "vcpus": android.vcpus(&d.udid)}))
        .collect()
}

/// `a`, the verdict on `items`, with the ceiling and the caps applied, when any is set.
pub(crate) fn cap(s: &mut Session, items: &[Item], a: &mut Admission) {
    if items.is_empty() {
        return;
    }
    let (ceiling, caps) = (ceiling(s), caps(s));
    if ceiling.is_none() && caps.is_empty() {
        return;
    }
    let rows = running(s);
    apply(a, items, &kinds(&rows), rows.len(), ceiling, &caps);
}

/// A boot of `items`, whose devices are `devices` beside them.
#[derive(Clone, Copy)]
pub(crate) struct Boot<'a> {
    pub method: &'a str,
    pub items: &'a [Item],
    pub devices: &'a [String],
}

/// A place for `boot`'s devices, taken before what runs is read, so that no two callers take the last
/// one together (#5922). `None` with no ceiling and no cap set, or when it can't be written (said on
/// stderr): the boot is then judged as if nothing else were on its way.
pub(crate) fn place(s: &Session, boot: Boot<'_>) -> Option<Place> {
    if boot.devices.is_empty() || (ceiling(s).is_none() && caps(s).is_empty()) {
        return None;
    }
    let book = place_book(s)?;
    Place::take(&book, boot.method, boot.items.iter().map(Running::from).collect(), boot.devices.to_vec())
        .map_err(|e| {
            sim_core::serve_log::warn(
                "sim_api",
                &format!("simee: can't take a place in {} ({e}); booting without one", book.dir().display()),
            )
        })
        .ok()
}

/// The devices on their way that a boot of `devices` counts: those before its `place`, or with none yet
/// all of them. Ones that can't be read are none, said on stderr.
fn on_their_way(s: &Session, devices: &[String], place: Option<&Place>) -> Vec<Coming> {
    let Some(book) = place_book(s) else { return Vec::new() };
    place.map_or_else(|| places::taken(&book, devices), Place::before).unwrap_or_else(|e| {
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: the places in {} can't be read ({e}); judging without them", book.dir().display()),
        );
        Vec::new()
    })
}

/// [`cap`] for a boot of `items`, `devices` beside them: what is on its way counts as running, and the
/// caps on boots in progress apply too. Answers what is on its way, for [`start`].
pub(crate) fn cap_boot(s: &mut Session, items: &[Item], devices: &[String], place: Option<&Place>, a: &mut Admission) -> Vec<Coming> {
    if items.is_empty() {
        return Vec::new();
    }
    let (ceiling, caps) = (ceiling(s), caps(s));
    if ceiling.is_none() && caps.is_empty() {
        return Vec::new();
    }
    // Before what runs: a device that starts running in between is found among both and counts once.
    let mut coming = on_their_way(s, devices, place);
    let rows = running(s);
    coming.retain(|c| !places::runs(&rows, c));
    let mut kinds = kinds(&rows);
    kinds.extend(coming.iter().map(|c| c.kind));
    let before = a.reasons.len();
    apply(a, items, &kinds, rows.len() + coming.len(), ceiling, &caps);
    if !coming.is_empty() {
        let held = a.reasons.len() - before;
        for reason in &mut a.reasons[..held] {
            reason.push_str(&format!("; {} counted don't run yet: other callers make or boot them", coming.len()));
        }
    }
    if items.iter().any(|i| caps.boots(i.platform).is_some()) {
        sim_host::farm::apply_boot_caps(a, items, booting(s, &coming), &caps);
    }
    coming
}

/// `coming` as the boots caps count it.
fn pending(coming: &[Coming]) -> Vec<Pending> {
    coming.iter().map(|c| (c.kind.platform, c.device.clone())).collect()
}

/// The boots in progress the boots caps count, with those of `coming`. Ones that can't be read are none, said on stderr.
fn booting(s: &Session, coming: &[Coming]) -> Booting {
    let Some(farm) = farm(s) else { return Booting::default() };
    farm.booting_beside(&pending(coming)).unwrap_or_else(|e| {
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: the boots in progress in {} can't be read ({e}); judging without them", farm.dir().display()),
        );
        Booting::default()
    })
}

/// Counts `boot` (one platform's, `want` devices at once) as in progress until the ticket drops, under
/// that platform's boots cap and beside the boots of `coming`: how many may boot at once, and the ticket. With
/// no cap set (or none that can be written, said on stderr) that is `want` and no ticket. With no
/// place free it is 0 and `a` is held, unless `over` (`admission: "ignore"`), which boots one anyway.
pub(crate) fn start(s: &Session, boot: Boot<'_>, coming: &[Coming], want: usize, over: bool, a: &mut Admission) -> (usize, Option<Ticket>) {
    let (caps, items) = (caps(s), boot.items);
    let Some((platform, cap)) = items.first().and_then(|i| Some((i.platform, caps.boots(i.platform)?))) else { return (want, None) };
    let Some(farm) = farm(s) else { return (want, None) };
    let entry = sim_host::farm::entry(boot.method, items, boot.devices.to_vec());
    match farm.start_beside(entry, platform, want, cap, over, &pending(coming)) {
        Ok(Some(t)) => (t.boots(), Some(t)),
        Ok(None) => {
            // Taken since `a` was judged.
            sim_host::farm::apply_boot_caps(a, items, Booting { android: cap, ios: cap }, &caps);
            (0, None)
        }
        Err(e) => {
            sim_core::serve_log::warn(
                "sim_api",
                &format!("simee: can't count a boot in {} ({e}); booting without the cap on boots", farm.dir().display()),
            );
            (want, None)
        }
    }
}

/// Applies the ceiling, over the `count` devices running, and the caps, over the `running` of them.
fn apply(a: &mut Admission, items: &[Item], running: &[Running], count: usize, ceiling: Option<usize>, caps: &Caps) {
    if let Some(c) = ceiling {
        sim_host::farm::apply_ceiling(a, count, c);
    }
    sim_host::farm::apply_caps(a, items, running, caps);
}

/// A place at the end of the queue for a boot that waits for admission. `None` without a state
/// directory, or when it can't be written (said on stderr): the boot then waits on the host alone.
pub(crate) fn join(s: &Session, method: &str, items: &[Item], devices: Vec<String>) -> Option<Ticket> {
    let farm = farm(s)?;
    farm.join(sim_host::farm::entry(method, items, devices))
        .map_err(|e| {
            sim_core::serve_log::warn(
                "sim_api",
                &format!("simee: can't join the boot queue in {} ({e}); waiting on the host alone", farm.dir().display()),
            )
        })
        .ok()
}

/// `a`, the verdict on booting `items`, held while boots are queued before `ticket`'s. Where every
/// platform in `items` has a boots cap, that cap counts the ones already booting, and only the
/// ones still waiting hold it: as many boot at once as the cap allows.
/// A waiting session ahead that would take a device made for it looks first at room this one finds.
pub(crate) fn queued(s: &Session, items: &[Item], mut a: Admission, ticket: Option<&Ticket>) -> Admission {
    let Some(t) = ticket else { return a };
    let caps = caps(s);
    let beside = items.iter().all(|i| caps.boots(i.platform).is_some());
    let ahead = t.ahead().map(|q| q.into_iter().filter(|q| !beside || q.booting_s.is_none()).collect::<Vec<_>>());
    if let Ok(ahead) = &ahead {
        t.let_look(&mut a, ahead, sim_host::farm::now_ms());
    }
    queued_by(a, Some((t.farm_dir().to_owned(), ahead)))
}

/// [`queued`] given what the ticket's `ahead` read: a queue that can't be read holds `a` too,
/// since booting then could start beside the head.
fn queued_by(mut a: Admission, ahead: Option<(std::path::PathBuf, io::Result<Vec<Queued>>)>) -> Admission {
    match ahead {
        None => {}
        Some((_, Ok(ahead))) => sim_host::farm::hold_for_queue(&mut a, &ahead),
        Some((dir, Err(e))) => sim_host::farm::hold_for_unread_queue(&mut a, &dir, &e),
    }
    a
}

pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "farm_status" => status(s, p),
        "farm_ceiling" => set_ceiling(s, p),
        other => Err(format!("unknown farm method `{other}`")),
    }
}

/// `farm_ceiling`'s `ceiling`: `None` when absent (read it), `Some(None)` for 0 (clear it).
fn ceiling_param(p: &Value) -> Result<Option<Option<usize>>, String> {
    match p.get("ceiling") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64().filter(|n| *n as usize <= MAX_CEILING) {
            Some(0) => Ok(Some(None)),
            Some(n) => Ok(Some(Some(n as usize))),
            None => Err(format!("ceiling must be a whole number from 0 (none) to {MAX_CEILING}")),
        },
    }
}

/// A cap's value in `farm_ceiling`: 0 clears it.
fn cap_value(name: &str, v: &Value) -> Result<Option<usize>, String> {
    match v.as_u64().filter(|n| *n as usize <= MAX_CEILING) {
        Some(0) => Ok(None),
        Some(n) => Ok(Some(n as usize)),
        None => Err(format!("{name} must be a whole number from 0 (none) to {MAX_CEILING}")),
    }
}

/// `caps` with `farm_ceiling`'s caps applied: a key given sets
/// that cap (0 clears it), one left out stays. `None` when none was given.
fn caps_param(p: &Value, mut caps: Caps) -> Result<Option<Caps>, String> {
    let mut given = false;
    for (name, slot) in [
        ("android", &mut caps.android),
        ("ios", &mut caps.ios),
        ("android_vcpus", &mut caps.android_vcpus),
        ("android_boots", &mut caps.android_boots),
        ("ios_boots", &mut caps.ios_boots),
    ] {
        if let Some(v) = p.get(name).filter(|v| !v.is_null()) {
            *slot = cap_value(name, v)?;
            given = true;
        }
    }
    match p.get("by_form_factor") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                let ff = FormFactor::ALL.into_iter().find(|f| f.as_str() == k).ok_or_else(|| {
                    format!("by_form_factor: `{k}` is not a form factor (phone, tablet, foldable, watch, tv, auto, vision)")
                })?;
                match cap_value(&format!("by_form_factor.{k}"), v)? {
                    Some(n) => caps.by_form_factor.insert(ff, n),
                    None => caps.by_form_factor.remove(&ff),
                };
            }
            given = true;
        }
        Some(_) => return Err("by_form_factor must be an object of form factor to limit, like {\"tablet\": 1}".to_owned()),
    }
    Ok(given.then_some(caps))
}

/// Whether `farm_ceiling` with these parameters sets a limit; with none given it only reads them.
pub fn sets_limits(p: &Value) -> bool {
    ["ceiling", "android", "ios", "android_vcpus", "android_boots", "ios_boots", "by_form_factor", "sleep_hold"]
        .iter()
        .any(|k| p.get(k).is_some_and(|v| !v.is_null()))
}

fn caps_json(c: &Caps) -> Value {
    json!({"android": c.android, "ios": c.ios, "android_vcpus": c.android_vcpus,
        "android_boots": c.android_boots, "ios_boots": c.ios_boots,
        "by_form_factor": c.by_form_factor.iter().map(|(f, n)| (f.as_str().to_owned(), json!(n))).collect::<serde_json::Map<_, _>>()})
}

fn sleep_hold_param(p: &Value) -> Result<Option<sim_host::sleep_hold::Setting>, String> {
    match p.get("sleep_hold") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .and_then(sim_host::sleep_hold::Setting::parse)
            .map(Some)
            .ok_or_else(|| sim_core::error_detail::coded("bad_request", "sleep_hold must be auto or never")),
    }
}

fn set_ceiling(s: &Session, p: &Value) -> Result<Value, String> {
    let want = ceiling_param(p)?;
    let farm = farm(s).ok_or(NO_STATE)?;
    let wanted_caps = caps_param(p, farm.caps().map_err(|e| e.to_string())?)?;
    let sleep_hold = sleep_hold_param(p)?;
    if let Some(c) = want {
        farm.set_ceiling(c).map_err(|e| format!("can't write the farm's ceiling in {}: {e}", farm.dir().display()))?;
    }
    if let Some(c) = wanted_caps {
        farm.set_caps(&c).map_err(|e| format!("can't write the farm's caps in {}: {e}", farm.dir().display()))?;
    }
    if let Some(setting) = sleep_hold {
        sim_host::sleep_hold::set_setting(&farm, setting)
            .map_err(|e| format!("can't write the farm's sleep_hold in {}: {e}", farm.dir().display()))?;
    }
    let now = farm.ceiling().map_err(|e| e.to_string())?;
    let c = farm.caps().map_err(|e| e.to_string())?;
    let mut out = caps_json(&c);
    out["ceiling"] = json!(now);
    out["sleep_hold"] = json!(sim_host::sleep_hold::setting(&farm).as_str());
    Ok(out)
}

/// Every limit set with what counts against it: the host ceiling (`scope: "host"`), then each cap.
fn limits(ceiling: Option<usize>, running: usize, caps: &Caps, kinds: &[Running], booting: Booting) -> Vec<Value> {
    let host = ceiling.map(|limit| json!({"scope": "host", "used": running, "limit": limit, "remaining": limit.saturating_sub(running)}));
    host.into_iter().chain(caps.usage(kinds, booting).iter().map(|u| json!(u))).collect()
}

/// A platform's booted devices as `devices` lists them, and its goldens, in the device set the call
/// names (`set`, else the environment's); `None` when they can't be listed.
fn booted_devices(s: &mut Session, platform: Platform, set: Option<&Value>) -> Option<(Vec<Value>, Vec<Value>)> {
    #[cfg(test)]
    if let Some(rows) = fake_running(s) {
        let booted = |r: &Value| json!({"udid": r["id"], "state": "Booted", "platform": r["platform"], "form_factor": r["form_factor"], "available": true});
        return Some((rows.iter().filter(|r| r["platform"] == json!(platform)).map(booted).collect(), Vec::new()));
    }
    let mut p = json!({"platform": platform, "booted": true, "brief": true});
    if let Some(set) = set {
        p["set"] = set.clone();
    }
    let rows = crate::methods::call(s, "devices", &p).ok()?;
    let rows = rows.as_array().cloned().unwrap_or_default();
    let goldens = if rows.is_empty() { Vec::new() } else { crate::session_broker::goldens(s, platform, set).unwrap_or_default() };
    Some((rows, goldens))
}

/// `farm_status`: the ceiling, the devices running and who holds each, the boots queued (in order,
/// with how long each has waited or booted), how many more phones of each platform the host admits
/// now and how many booted ones a session could have without a boot.
fn status(s: &mut Session, p: &Value) -> Result<Value, String> {
    let farm = farm(s);
    let ceiling = ceiling(s);
    let caps = caps(s);
    let queue = match &farm {
        Some(f) => f.queue().map_err(|e| format!("can't read the boot queue in {}: {e}", f.dir().display()))?,
        None => Vec::new(),
    };
    let mut devices = running_rated(s);
    let leases = crate::lease::all_held();
    for row in &mut devices {
        leases.put(row, "id");
    }
    #[cfg(test)]
    let state = s.fake_state_dir.clone();
    #[cfg(not(test))]
    let state = crate::state_dir();
    let kinds = kinds(&devices);
    let booting = booting(s, &[]);
    crate::methods::observe(s);
    let platforms: &[Platform] = if cfg!(target_os = "macos") { &Platform::ALL } else { &[Platform::Android] };
    let mut listed: Vec<_> = platforms.iter().map(|&platform| (platform, booted_devices(s, platform, p.get("set")))).collect();
    if let Some(within) = p.get(crate::WITHIN) {
        for (rows, _) in listed.iter_mut().filter_map(|(_, l)| l.as_mut()) {
            rows.retain(|r| within["devices"].as_array().is_some_and(|ids| ids.contains(&r["udid"])));
        }
    }
    // A phone of each platform, then every other kind that has one booted.
    let mut form_factors = FormFactor::ALL.to_vec();
    form_factors.sort_by_key(|f| *f != FormFactor::Phone);
    let headroom: Vec<Value> = form_factors
        .into_iter()
        .flat_map(|f| listed.iter().map(move |l| (f, l)))
        .filter_map(|(form_factor, (platform, listed))| {
            let platform = *platform;
            let n = listed.as_ref().map(|(rows, goldens)| {
                let leased = |id: &str| leases.holds(&json!(platform), id);
                crate::session_broker::booted(state.as_deref(), rows, goldens, (platform, form_factor), leased)
            });
            if form_factor != FormFactor::Phone && n.is_none_or(|n| n.booted == 0) {
                return None;
            }
            let item = Item { platform, form_factor: Some(form_factor), profile: Profile::Default, vcpus: None };
            let mut one = crate::methods::host_admission(s, &[item], 1);
            let mut many = crate::methods::host_admission(s, &[item; HEADROOM_PROBE], 1);
            apply(&mut one, &[item], &kinds, devices.len(), ceiling, &caps);
            sim_host::farm::apply_boot_caps(&mut one, &[item], booting, &caps);
            apply(&mut many, &[item; HEADROOM_PROBE], &kinds, devices.len(), ceiling, &caps);
            sim_host::farm::apply_boot_caps(&mut many, &[item; HEADROOM_PROBE], booting, &caps);
            Some(json!({"platform": platform, "form_factor": form_factor, "admissible": many.predicted.admissible,
                "booted": n.map(|n| n.booted), "held": n.map(|n| n.held), "reusable": n.map(|n| n.reusable),
                "verdict": verdict_name(one.verdict), "reasons": one.reasons}))
        })
        .collect();
    Ok(json!({
        "ceiling": ceiling,
        "limits": limits(ceiling, devices.len(), &caps, &kinds, booting),
        "running": devices.len(),
        "devices": devices,
        "queue": queue,
        "headroom": headroom,
        "dir": farm.as_ref().map(|f| f.dir().display().to_string()),
        "recordings": crate::record::host_usage(),
        "sleep_hold": crate::sleep_hold::report(farm.as_ref()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tracker over one running emu (`fold`, pid 7) that has taken `samples` one-second samples.
    fn tracker_report(samples: u64) -> sim_host::usage::Report {
        use sim_host::usage::{Attribution, Counters, Group, Kind, Observation, Tracker};
        let devices = vec![Group { kind: Kind::Emu, id: "fold".into(), root: 7, pids: vec![7], apps: vec![] }];
        let mut t = Tracker::new(4);
        for second in 0..samples {
            t.update(Observation {
                at_ns: second * 1_000_000_000,
                attribution: Attribution { devices: devices.clone(), simee: vec![] },
                counters: [(7, Counters { start_ns: 1, cpu_ns: second * 500_000_000, ..Counters::default() })].into(),
                host_ticks: None,
            });
        }
        let mut report = t.report();
        report.available = true;
        report
    }

    #[test]
    fn a_device_has_no_cpu_rate_until_the_sampler_has_two_samples() {
        let mut s = Session::default();
        // What `running` (admission) reads right after the sampler started: one sample, no interval.
        let cold = running_from(&mut s, || tracker_report(1));
        assert_eq!(cold[0]["cpu_pct"], json!({"1s": null, "1m": null}), "{cold:?}");
        // What `farm_status` waits for (#4209): the second sample rates the device.
        let rated = running_from(&mut s, || tracker_report(2));
        assert_eq!((rated[0]["id"].as_str(), rated[0]["kind"].as_str()), (Some("fold"), Some("emu")), "{rated:?}");
        assert_eq!((rated[0]["cpu_pct"]["1s"].as_f64(), rated[0]["cpu_pct"]["1m"].as_f64()), (Some(50.0), Some(50.0)), "{rated:?}");
    }

    #[test]
    fn ceiling_parameters() {
        assert_eq!(ceiling_param(&json!({})), Ok(None));
        assert_eq!(ceiling_param(&json!({"ceiling": 0})), Ok(Some(None)));
        assert_eq!(ceiling_param(&json!({"ceiling": 6})), Ok(Some(Some(6))));
        let bad = Err("ceiling must be a whole number from 0 (none) to 1000".to_owned());
        assert_eq!(ceiling_param(&json!({"ceiling": 1001})), bad);
        assert_eq!(ceiling_param(&json!({"ceiling": -1})), bad);
        assert_eq!(ceiling_param(&json!({"ceiling": "six"})), bad);
    }

    fn one_phone() -> Admission {
        use sim_host::admission::{HostState, Limits, admit, seed};
        use sim_host::verdict::{Decision, Verdict};
        let host = HostState {
            cpus: 16,
            load1: Some(sim_host::Steady::new(1.0)),
            idle_pct: None,
            memory_total_bytes: Some(64 << 30),
            memory_available_bytes: None,
            memory_free_pct: Some(80.0),
            now: Decision { verdict: Verdict::Admit, reason: String::new(), reasons: Vec::new(), load_limit: 24.0 },
            basis: None,
        };
        let items = [Item { platform: Platform::Android, form_factor: Some(FormFactor::Phone), profile: Profile::Default, vcpus: None }];
        admit(&host, &items, 1, seed, &Limits::default())
    }

    #[test]
    fn a_queue_that_cant_be_read_holds_the_boot() {
        use sim_host::verdict::Verdict;
        let free = one_phone();
        assert_eq!((free.verdict, free.predicted.admissible), (Verdict::Admit, 1), "a calm host admits");
        // No ticket, or nobody ahead: unchanged.
        assert_eq!(queued_by(one_phone(), None), free);
        assert_eq!(queued_by(one_phone(), Some((std::path::PathBuf::new(), Ok(Vec::new())))), free);
        // An I/O error reading the queue: held, never booted beside the head.
        let err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let a = queued_by(one_phone(), Some((std::path::PathBuf::from("/q"), Err(err))));
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert!(a.reasons[0].starts_with("queue: can't read the boot queue (denied) in /q;"), "{:?}", a.reasons);
        assert!(a.reasons[0].contains("permissions"), "{:?}", a.reasons);
    }

    #[test]
    fn sleep_hold_is_auto_or_never_and_setting_it_is_a_write() {
        use sim_host::sleep_hold::Setting;
        assert_eq!(sleep_hold_param(&json!({})), Ok(None));
        assert_eq!(sleep_hold_param(&json!({"sleep_hold": "never"})), Ok(Some(Setting::Never)));
        for bad in [json!("on"), json!(true)] {
            assert_eq!(
                sleep_hold_param(&json!({"sleep_hold": bad})).expect_err("refused"),
                "bad_request: sleep_hold must be auto or never"
            );
        }
        assert!(sets_limits(&json!({"sleep_hold": "auto"})) && !sets_limits(&json!({"sleep_hold": null})));
    }
}
