//! Wear OS `watch-phone` links between Android devices (#445, docs/design/device-links.md "Wear OS
//! through emu"): the `adb-forward` mechanism. The pair is a record in both AVDs' `links.json`
//! (`records.rs`) naming the host port the phone forwards to the companion, the watch's node and
//! the companion package; the bridge and the pairing live in the adb server and the guests
//! (`sim_android::wear`), and the state is derived from what they say now, never stored.
//!
//! [`fn@link`] pairs two running devices (bridge, then the companion's handshake; a consent screen
//! leaves the link `pending` with what to do). [`reconcile_all`] rebuilds a saved pair's bridge
//! when both devices run and it is gone, with the saved port, which runs at server start, after a
//! boot and from `link_status`. [`unlink`] takes the bridge down on the devices that run and
//! leaves a tombstone in the copy of one that doesn't, which [`reconcile_all`] applies when that
//! device boots.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::wear::{End, Handshake, Unbridged};
use sim_core::form_factor::FormFactor;
use sim_core::link::{self, LinkKind, LinkState, Params, Record, RecordMember, Role};
use sim_core::platform::Platform;
use sim_guest::wear::{self, COMPANION_PORT, LEGACY_COMPANION, Observed, PairingProgress, PairingStatus};
use sim_guest::wear_direct as account_free;

use super::records::{self, Dev, RecordHost};

/// What the preflight reads of a running member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WearFacts {
    pub api: u32,
    pub play_store: bool,
    pub gms: Option<u32>,
}

/// What a pair's two guests and the adb server say about it now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WearSeen {
    /// The phone forwards the pair's port to the companion's.
    pub forward: bool,
    /// The watch reverses its 5601 to the pair's port.
    pub reverse: bool,
    pub companion_installed: Option<bool>,
    pub watch_node: Option<String>,
    pub status: Option<PairingStatus>,
}

/// How long `link` waits for the companion to finish.
const WAIT: Duration = sim_android::wear::HANDSHAKE_WAIT;

/// The phone and the watch of a record's members, `None` for one that no longer exists.
fn sides(members: &[(RecordMember, Option<Dev>)]) -> (Option<&Dev>, Option<&Dev>) {
    let side = |role: Role| members.iter().find(|(m, _)| m.role == role.as_str()).and_then(|(_, d)| d.as_ref());
    (side(Role::Phone), side(Role::Watch))
}

/// A pair's state, why and what a person has to do, derived from its members and, when both run,
/// from what the guests say now; `progress` is the companion's last state of a handshake this call
/// ran.
pub fn state(
    host: &mut dyn RecordHost,
    r: &Record,
    members: &[(RecordMember, Option<Dev>)],
    progress: Option<&PairingProgress>,
) -> (LinkState, String, Option<String>) {
    let gone: Vec<&str> = members.iter().filter(|(_, d)| d.is_none()).map(|(m, _)| m.device.as_str()).collect();
    if !gone.is_empty() {
        let verb = if gone.len() == 1 { "no longer exists" } else { "no longer exist" };
        return (LinkState::Broken, format!("{} {verb}", gone.join(" and ")), Some(format!("`unlink` {}", r.id)));
    }
    let (Some(phone), Some(watch)) = sides(members) else {
        return (LinkState::Broken, "the link has no phone and watch".into(), Some(format!("`unlink` {}", r.id)));
    };
    let seen = if phone.running && watch.running {
        match r.params.phone_port {
            Some(port) => match host.wear_observe(phone, watch, port, r.params.direct) {
                Ok(seen) => seen,
                Err(e) => return (LinkState::Pending, format!("the pairing can't be read yet: {e}"), None),
            },
            None => WearSeen::default(),
        }
    } else {
        // Not asked of a guest that isn't there: the running flags decide.
        WearSeen { forward: true, reverse: true, ..WearSeen::default() }
    };
    let s = wear::pair_state(&Observed {
        phone: &phone.name,
        watch: &watch.name,
        phone_running: phone.running,
        watch_running: watch.running,
        forward: seen.forward,
        reverse: seen.reverse,
        companion_installed: seen.companion_installed,
        watch_node: seen.watch_node.as_deref().or(r.params.node.as_deref()),
        status: seen.status.as_ref(),
        progress,
    });
    (s.state, s.reason.unwrap_or_else(|| "paired and connected".into()), s.needs)
}

/// The facts a pairing preflight reads, as the member `wear::preflight` takes.
fn member<'a>(dev: &'a Dev, facts: &WearFacts) -> wear::Member<'a> {
    wear::Member {
        name: &dev.name,
        form_factor: dev.form_factor.unwrap_or(FormFactor::Phone),
        api: facts.api,
        play_store: facts.play_store,
        gms: facts.gms,
    }
}

/// Takes a bridge this call made down again: the devices run, so both halves go; the companion
/// is left alone (a fresh pair that failed never cleared another's data).
fn undo(host: &mut dyn RecordHost, phone: &Dev, watch: &Dev, port: u16, others: &[u16]) {
    if let Err(e) = host.wear_unbridge(Some(phone), Some(watch), port, LEGACY_COMPANION, others) {
        sim_core::serve_log::warn(
            "sim_prefs_links",
            &format!("simee: taking down the bridge of {} and {} failed: {e}", phone.name, watch.name),
        );
    }
}

/// `link` for a Wear OS watch and its phone: both must run. Nothing is saved before the images
/// and Play services pass the preflight; a bridge this call made is taken down again when the
/// handshake fails, so a failed call leaves what it found. A Play phone's setup reboots it, which
/// takes the bridges of its other watches down with its adb forwards: once the link's locks are
/// let go, those are rebuilt (`rebuild_on`) and the answer's `rebuilt` (or the error) says so.
pub fn link(host: &mut dyn RecordHost, devs: &[Dev], roles: &[Role], p: &Value) -> Result<Value, String> {
    let mut rebooted = None;
    let out = link_held(host, devs, roles, p, &mut rebooted);
    let Some(phone) = rebooted else { return out };
    let said = rebuild_on(host, &phone);
    match out {
        Ok(mut v) => {
            if !said.is_empty() {
                v["rebuilt"] = json!(said);
            }
            Ok(v)
        }
        Err(e) if said.is_empty() => Err(e),
        Err(e) => Err(format!("{e}; after its reboot: {}", said.join("; "))),
    }
}

/// Rebuilds every watch bridge on `phone` that is gone (`reconcile`, each under its members'
/// locks): what it did or failed at, one line each.
fn rebuild_on(host: &mut dyn RecordHost, phone: &Dev) -> Vec<String> {
    let records = match records::every(host) {
        Ok(r) => r,
        Err(e) => return vec![format!("reading the links of {} failed: {e}", phone.name)],
    };
    let on_phone = |r: &&Record| {
        r.kind == LinkKind::WatchPhone.as_str()
            && r.member_with_role(Role::Phone)
                .is_some_and(|m| Platform::parse(&m.platform) == Some(Platform::Android) && m.device.eq_ignore_ascii_case(&phone.id))
    };
    records
        .iter()
        .filter(on_phone)
        .filter_map(|r| match reconcile(host, r) {
            Ok(said) => said,
            Err(e) => Some(format!("rebuilding link {}'s bridge failed: {e}", r.id)),
        })
        .collect()
}

/// [`fn@link`] under the members' link locks; `rebooted` is set to the phone once its setup has
/// rebooted it.
fn link_held(host: &mut dyn RecordHost, devs: &[Dev], roles: &[Role], p: &Value, rebooted: &mut Option<Dev>) -> Result<Value, String> {
    // Wear OS has no "active watch": every linked watch is.
    let _ = p;
    let at = |role: Role| roles.iter().position(|r| *r == role).map(|i| &devs[i]).expect("plan gives a watch-phone link both roles");
    let (phone, watch) = (at(Role::Phone), at(Role::Watch));
    let down: Vec<String> = [phone, watch].iter().filter(|d| !d.running).map(|d| d.name.clone()).collect();
    if !down.is_empty() {
        return Err(format!("pairing needs both devices running: boot {} first (the phone first)", down.join(" and ")));
    }
    let (pf, wf) = (host.wear_facts(phone)?, host.wear_facts(watch)?);
    // A phone without the Play Store has no companion to pair through: the account-free path
    // (sim_guest::wear_direct) when the phone can do it, else the companion's, saying why not.
    let (direct, why_not) = match host.wear_direct_facts(phone) {
        Ok(f) if !pf.play_store => {
            let why = account_free::preflight(&phone.name, &f);
            (why.is_empty(), why)
        }
        _ => (false, Vec::new()),
    };
    // A Play phone without the watch's companion app can't pair through it (installing it needs a
    // Google sign-in): one debug boot sets it up account-free instead (sim_android::wear_debug).
    let play = if pf.play_store { host.wear_play_facts(phone, watch).ok().filter(|f| !f.companion_installed) } else { None };
    let play_direct = match &play {
        Some(f) => {
            let why = account_free::play_preflight(&phone.name, f);
            if !why.is_empty() {
                return Err(format!(
                    "{} and {} can't be paired: {} has no companion app for {} and can't be set up without one: {}",
                    phone.name,
                    watch.name,
                    phone.name,
                    watch.name,
                    why.join("; ")
                ));
            }
            true
        }
        None => false,
    };
    let direct = direct || play_direct;
    // The Play Store is what the companion path asks of the phone: the account-free one doesn't.
    let phone_facts = if direct { WearFacts { play_store: true, ..pf.clone() } } else { pf.clone() };
    let problems = wear::preflight(&member(phone, &phone_facts), &member(watch, &wf));
    if !problems.is_empty() {
        let mut list: Vec<String> = problems.iter().map(ToString::to_string).collect();
        if !why_not.is_empty() {
            list.push(format!("without a companion: {}", why_not.join("; ")));
        }
        return Err(format!("{} and {} can't be paired: {}", phone.name, watch.name, list.join("; ")));
    }
    let ids: Vec<(Platform, &str)> = devs.iter().map(|d| (d.platform, d.id.as_str())).collect();
    let mut _held = Vec::new();
    for d in records::sorted(devs) {
        _held.push(host.hold(d)?);
    }
    let all = records::all_records(host)?;
    let live: Vec<&Record> = all.iter().filter(|r| !r.is_tombstone() && r.kind == LinkKind::WatchPhone.as_str()).collect();
    let existing = live.iter().find(|r| r.same_members(&ids)).map(|r| (*r).clone());
    if existing.is_none()
        && let Some(other) = live.iter().find(|r| r.has(Platform::Android, &watch.id))
    {
        let with = other.member_with_role(Role::Phone).map_or("another phone", |m| m.device.as_str());
        return Err(format!("{} is already linked to {with} ({}): a watch has one phone; `unlink` it first", watch.name, other.id));
    }
    let taken = link::bridge_ports(&all, existing.as_ref().map_or("", |r| r.id.as_str()));
    let others = link::phone_bridge_ports(&all, &phone.id, existing.as_ref().map_or("", |r| r.id.as_str()));
    let saved = existing.as_ref().and_then(|r| r.params.phone_port).filter(|p| !taken.contains(p));
    let mut note = None;
    // Whether this call wrote the phone's server row: then nothing else owns it yet. Only the
    // `su` path counts: a Play phone's row is written during its debug boot, and its later user
    // build can't remove it.
    let mut row_added = false;
    if play_direct {
        // Before the bridge: the setup reboots the phone, which takes its forwards down.
        let done = host
            .wear_play_prepare(phone)
            .map_err(|e| format!("making {} serve {} without a companion failed: {e}", phone.name, watch.name))?;
        if done.rebooted {
            *rebooted = Some(phone.clone());
            note = Some(format!(
                "{} was set up to serve watches without a companion: one debug boot (`emu -debug-boot`, adb root) and a normal \
                 boot; later boots are normal user-build boots",
                phone.name
            ));
        }
    } else if direct {
        // Once per phone, and a no-op when it is done: before the bridge, so a phone that can't
        // serve leaves nothing to take down.
        row_added = host
            .wear_direct_prepare(phone)
            .map_err(|e| format!("making {} serve {} without a companion failed: {e}", phone.name, watch.name))?
            .row_added;
    }
    let port = host.wear_bridge(phone, watch, saved, &taken)?;
    let fresh = existing.is_none();

    // A pair Play services still has (a re-link) needs no handshake.
    let mut record = existing.clone().unwrap_or_else(|| Record {
        id: String::new(),
        kind: LinkKind::WatchPhone.as_str().into(),
        mechanism: link::ADB_FORWARD.into(),
        rev: 0,
        members: Vec::new(),
        params: Params::default(),
        since: None,
    });
    record.params.phone_port = Some(port);
    let members = [(member_of(phone, Role::Phone), Some(phone.clone())), (member_of(watch, Role::Watch), Some(watch.clone()))];
    let paired = existing.is_some() && state(host, &record, &members, None).0 == LinkState::Active;
    let mut progress = None;
    if !paired && direct {
        match host.wear_direct_verify(phone, watch) {
            Ok(node) => {
                record.params.node = Some(node);
                record.params.companion = None;
                record.params.direct = true;
            }
            Err(e) => {
                if fresh {
                    undo(host, phone, watch, port, &others);
                }
                // No record owns the row this call wrote: take it away, as `unlink` would.
                let left = if row_added {
                    host.wear_direct_remove(phone).err().map(|e| format!("; removing the server row failed: {e}"))
                } else {
                    None
                };
                return Err(format!(
                    "pairing {} with {} without a companion failed: {e}{}",
                    watch.name,
                    phone.name,
                    left.unwrap_or_default()
                ));
            }
        }
    } else if !paired {
        let shake: Result<Handshake, String> = host.wear_handshake(phone, watch, WAIT);
        let shake = match shake {
            Ok(h) => h,
            Err(e) => {
                if fresh {
                    undo(host, phone, watch, port, &others);
                }
                return Err(format!("pairing {} with {} failed: {e}", watch.name, phone.name));
            }
        };
        progress = shake.progress.last().cloned();
        if matches!(shake.end, End::Finished(PairingProgress::Failure | PairingProgress::Canceled)) {
            if fresh {
                undo(host, phone, watch, port, &others);
            }
            let how = progress.as_ref().map_or("failed", |s| s.as_str());
            return Err(format!("the companion on {} reported {how} pairing {}: nothing was linked", phone.name, watch.name));
        }
        record.params.node = Some(shake.node);
        record.params.companion = Some(shake.companion);
    }
    if fresh {
        record.id = host.new_id()?;
        record.members = vec![member_of(phone, Role::Phone), member_of(watch, Role::Watch)];
    }
    let changed = existing.as_ref() != Some(&record);
    let in_step = existing
        .as_ref()
        .is_some_and(|f| devs.iter().all(|d| host.read(d).is_ok_and(|c| c.iter().any(|r| r.id == f.id && r.rev == f.rev))));
    if changed {
        record.rev += 1;
        record.since = Some(host.now());
    }
    if (changed || !in_step)
        && let Err((any_saved, e)) = records::save(host, &record, devs)
    {
        if !any_saved && fresh {
            undo(host, phone, watch, port, &others);
        }
        return Err(e);
    }
    let mut out = json!({"link": records::link_json_with(host, &record, None, progress.as_ref())?});
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    Ok(out)
}

fn member_of(d: &Dev, role: Role) -> RecordMember {
    RecordMember { platform: d.platform.as_str().into(), device: d.id.clone(), role: role.as_str().into() }
}

/// What taking a pair's link away did: the copies removed or left as tombstones, and each step
/// that failed.
pub fn unlink(host: &mut dyn RecordHost, r: &Record, members: &[(RecordMember, Option<Dev>)]) -> (bool, Vec<String>) {
    let mut errors = Vec::new();
    let (phone, watch) = sides(members);
    fn running(d: Option<&Dev>) -> Option<&Dev> {
        d.filter(|d| d.running)
    }
    if let (Some(port), true) = (r.params.phone_port, running(phone).is_some() || running(watch).is_some()) {
        let others = match records::all_records(host) {
            Ok(all) => link::phone_bridge_ports(&all, phone.map_or("", |p| p.id.as_str()), &r.id),
            Err(e) => {
                errors.push(format!("reading the phone's other pairs: {e}"));
                // Unknown others: keep the phone's shared state rather than clear it.
                vec![0]
            }
        };
        let companion = r.params.companion.as_deref().unwrap_or(LEGACY_COMPANION);
        match host.wear_unbridge(running(phone), running(watch), port, companion, &others) {
            Ok(Unbridged { problems, .. }) => errors.extend(problems),
            Err(e) => errors.push(format!("taking down the bridge: {e}")),
        }
    }
    if r.params.direct
        && let Some(phone) = running(phone)
    {
        match release_phone(host, phone, r) {
            Ok(_) => {}
            Err(e) => errors.push(format!("taking {}'s serving away: {e}", phone.name)),
        }
    }
    let mut removed = 0;
    let mut remove = |host: &mut dyn RecordHost, d: &Dev, keep_tombstone: bool| {
        let tomb = r.tombstone();
        let result = host.update(d, &mut |links: &mut Vec<Record>| {
            links.retain(|l| l.id != r.id);
            if keep_tombstone {
                links.push(tomb.clone());
            }
        });
        match result {
            Ok(()) => removed += 1,
            Err(e) => errors.push(format!("{}'s copy: {e}", d.name)),
        }
    };
    for (_, d) in members {
        if let Some(d) = d {
            // The guest of a device that is shut down still holds its half: the tombstone takes
            // it down at its next boot.
            remove(host, d, !d.running && r.params.phone_port.is_some());
        }
    }
    (removed > 0 || members.iter().all(|(_, d)| d.is_none()), errors)
}

/// Takes `phone`'s account-free serving (the server row) away when `r`, being removed, was the
/// last such pair on it: whether it did. The flag stays: it only lets Play services run Wear.
fn release_phone(host: &mut dyn RecordHost, phone: &Dev, r: &Record) -> Result<bool, String> {
    let all = records::all_records(host)?;
    let others = all.iter().any(|o| {
        o.id != r.id
            && !o.is_tombstone()
            && o.params.direct
            && o.member_with_role(Role::Phone)
                .is_some_and(|m| m.platform == Platform::Android.as_str() && m.device.eq_ignore_ascii_case(&phone.id))
    });
    if others {
        return Ok(false);
    }
    Ok(host.wear_direct_remove(phone)?.row_removed)
}

/// `link_status` of a pair: the generic checks of each member, then the bridge and the pairing,
/// after a bridge that is down (both running) is rebuilt.
pub fn status(host: &mut dyn RecordHost, r: &Record) -> Result<Value, String> {
    let mut r = r.clone();
    let note = reconcile(host, &r).unwrap_or_else(|e| Some(format!("rebuilding the bridge failed: {e}")));
    if note.is_some() {
        // The rebuild may have moved the port: read the record again.
        r = records::find(host, &r.id)?;
    }
    let members = records::members_for(host, &r)?;
    let check = |name: String, ok: bool, detail: String| json!({"name": name, "ok": ok, "detail": detail});
    let mut checks = Vec::new();
    for (m, d) in &members {
        let detail = match d {
            Some(d) => format!("{} ({})", d.name, m.device),
            None => format!("{} no longer exists", m.device),
        };
        checks.push(check(format!("{} exists", m.role), d.is_some(), detail));
    }
    for (m, d) in &members {
        let up = d.as_ref().is_some_and(|d| d.running);
        checks.push(check(format!("{} running", m.role), up, if up { "booted" } else { "shut down" }.into()));
    }
    if let (Some(phone), Some(watch)) = sides(&members)
        && phone.running
        && watch.running
    {
        match r.params.phone_port {
            Some(port) => match host.wear_observe(phone, watch, port, r.params.direct) {
                Ok(seen) => {
                    let (fwd, rev) = (seen.forward, seen.reverse);
                    checks.push(check(
                        format!("forward {}:{port}", phone.name),
                        fwd,
                        if fwd {
                            format!("tcp:{port} on the host reaches {}'s port {COMPANION_PORT}", phone.name)
                        } else {
                            format!("tcp:{port} to {}'s port {COMPANION_PORT} is gone", phone.name)
                        },
                    ));
                    checks.push(check(
                        format!("reverse {}:{COMPANION_PORT}", watch.name),
                        rev,
                        if rev {
                            format!("{}'s port {COMPANION_PORT} reaches tcp:{port} on the host", watch.name)
                        } else {
                            format!("{}'s reverse of {COMPANION_PORT} to tcp:{port} is gone", watch.name)
                        },
                    ));
                    if let Some(installed) = seen.companion_installed {
                        checks.push(check("companion installed".into(), installed, format!("on {}", phone.name)));
                    }
                    let node = seen.watch_node.as_deref().or(r.params.node.as_deref());
                    let connected = node.zip(seen.status.as_ref()).is_some_and(|(n, s)| s.is_connected(n));
                    checks.push(check(
                        "watch connected".into(),
                        connected,
                        if connected {
                            format!("{} lists {} connected", phone.name, watch.name)
                        } else {
                            format!("{} doesn't list {} connected", phone.name, watch.name)
                        },
                    ));
                }
                Err(e) => checks.push(check("pairing status".into(), false, format!("can't be read: {e}"))),
            },
            None => checks.push(check("bridge".into(), false, "the link has no saved port: `link` the devices again".into())),
        }
    }
    let mut out = json!({"link": records::link_json_with(host, &r, None, None)?, "checks": checks});
    if let Some(note) = note {
        out["rebuilt"] = json!(note);
    }
    Ok(out)
}

/// `r`'s members when both devices run and its bridge is gone: what a rebuild is owed.
type Members = Vec<(RecordMember, Option<Dev>)>;

fn rebuild_owed(host: &mut dyn RecordHost, r: &Record) -> Result<Option<Members>, String> {
    if r.mechanism != link::ADB_FORWARD || r.is_tombstone() {
        return Ok(None);
    }
    let members = records::members_for(host, r)?;
    let (Some(phone), Some(watch)) = sides(&members) else { return Ok(None) };
    if !(phone.running && watch.running) {
        return Ok(None);
    }
    if let Some(port) = r.params.phone_port {
        let seen = host.wear_observe(phone, watch, port, r.params.direct)?;
        if seen.forward && seen.reverse {
            return Ok(None);
        }
    }
    Ok(Some(members))
}

/// Rebuilds `r`'s bridge when both devices run and it is gone, with the saved port when it is
/// still free: what it did, `None` when there was nothing to do. The record is read again under
/// the members' link locks, so an `unlink` (which holds them too) that got there first is not
/// undone, and a port that moved meanwhile is the one kept.
pub fn reconcile(host: &mut dyn RecordHost, r: &Record) -> Result<Option<String>, String> {
    let Some(members) = rebuild_owed(host, r)? else { return Ok(None) };
    let devs: Vec<Dev> = members.iter().filter_map(|(_, d)| d.clone()).collect();
    let _held: Vec<_> = records::sorted(&devs).into_iter().map(|d| host.hold(d)).collect::<Result<_, _>>()?;
    let Some(r) = records::every(host)?.into_iter().find(|c| c.id == r.id) else { return Ok(None) };
    let Some(members) = rebuild_owed(host, &r)? else { return Ok(None) };
    let (Some(phone), Some(watch)) = sides(&members) else { return Ok(None) };
    let all = records::all_records(host)?;
    let taken = link::bridge_ports(&all, &r.id);
    // Another record naming this record's port (a copy edited by hand, a clone) moves this pair on.
    let saved = r.params.phone_port.filter(|p| !taken.contains(p));
    let port = host.wear_bridge(phone, watch, saved, &taken)?;
    if r.params.phone_port != Some(port) {
        let mut next = r.clone();
        next.params.phone_port = Some(port);
        next.rev += 1;
        let devs: Vec<Dev> = members.iter().filter_map(|(_, d)| d.clone()).collect();
        records::save(host, &next, &devs).map_err(|(_, e)| e)?;
    }
    Ok(Some(format!("rebuilt the bridge of {} and {} on host port {port}", phone.name, watch.name)))
}

/// The work a start, a boot or a server's start owes the saved pairs: every pair whose devices
/// both run and whose bridge is gone is rebuilt, and a running device's tombstones are applied.
/// What it did or failed at, one line each; nothing here fails the caller.
pub fn reconcile_all(host: &mut dyn RecordHost) -> Vec<String> {
    let mut said = Vec::new();
    let Ok(devs) = host.all() else { return said };
    for dev in devs.iter().filter(|d| d.platform == Platform::Android && d.running) {
        let Ok(copy) = host.read(dev) else { continue };
        for tomb in copy.iter().filter(|r| r.is_tombstone() && r.mechanism == link::ADB_FORWARD) {
            said.push(match apply_tombstone(host, dev, tomb) {
                Ok(m) => m,
                Err(e) => format!("taking down {}'s half of link {} failed: {e}", dev.name, tomb.id),
            });
        }
    }
    let Ok(records) = records::every(host) else { return said };
    for r in records.iter().filter(|r| r.mechanism == link::ADB_FORWARD) {
        match reconcile(host, r) {
            Ok(Some(m)) => said.push(m),
            Ok(None) => {}
            Err(e) => said.push(format!("rebuilding link {}'s bridge failed: {e}", r.id)),
        }
    }
    said
}

/// Takes `dev`'s half of a removed pair down and drops the tombstone.
fn apply_tombstone(host: &mut dyn RecordHost, dev: &Dev, tomb: &Record) -> Result<String, String> {
    if let Some(port) = tomb.params.phone_port {
        let is_phone = tomb.member_with_role(Role::Phone).is_some_and(|m| m.device.eq_ignore_ascii_case(&dev.id));
        let all = records::all_records(host)?;
        let others = link::phone_bridge_ports(&all, &dev.id, &tomb.id);
        let companion = tomb.params.companion.as_deref().unwrap_or(LEGACY_COMPANION);
        let (phone, watch) = if is_phone { (Some(dev), None) } else { (None, Some(dev)) };
        let done = host.wear_unbridge(phone, watch, port, companion, &others)?;
        if !done.problems.is_empty() {
            return Err(done.problems.join("; "));
        }
        if is_phone && tomb.params.direct {
            release_phone(host, dev, tomb).map_err(|e| format!("taking {}'s serving away: {e}", dev.name))?;
        }
    }
    host.update(dev, &mut |links: &mut Vec<Record>| links.retain(|l| l.id != tomb.id))?;
    Ok(format!("took down {}'s half of the removed link {}", dev.name, tomb.id))
}

#[cfg(test)]
mod tests;
