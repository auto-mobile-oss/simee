//! The links simee keeps itself (docs/design/device-links.md, "Persistence"): every kind but an
//! iOS watch pair, which is CoreSimulator's. Today that is `headset-phone` (#535): on iOS a record
//! with roles and no transport (`network`: simulators already share the host's network), for an
//! Android XR headset and a phone `net-forward` (the ports the members listen on, forwarded to the
//! host with `adb forward`). Android XR glasses and their phone get `bt-netsim` (#1455): each
//! member's emu bridges its Bluetooth to the link's own netsimd at boot (the link's id is the
//! netsim group), and the phone's Glasses app pairs them over it.
//!
//! Each member keeps a copy in its `links.json` (Android: `<avd>/simee/`; iOS: `<data>/simee/`),
//! written under the file's lock (`sim_android::StateLock`) to a temp file and renamed. Of copies
//! that differ the higher `rev` wins; a copy that doesn't name its own device (a clone's) is
//! ignored; a record that doesn't parse is skipped with a warning. The state isn't stored: `links`
//! derives it from the members, `link_status` from probing the forwards as well.

use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_core::link::{self, Forward, LinkKind, LinkState, Member, Record, RecordMember, Role};
use sim_core::platform::Platform;

use sim_android::wear::{Handshake, Unbridged};
use sim_android::wear_direct::{Prepared as DirectPrepared, Removed as DirectRemoved};
use sim_core::wear::PairingProgress;
use sim_core::wear_direct::Facts as DirectFacts;
use sim_core::wear_direct::PlayFacts;

use super::wear::{self, WearFacts, WearSeen};
use crate::params::{opt_bool, str_param};

/// What a host with no adb says of a Wear OS call.
const NO_WEAR: &str = "Wear OS pairing runs adb on Android devices";

/// Each member's copy of its links, in its state directory.
pub const LINKS_FILE: &str = "links.json";

/// The lock a `link` call holds on each member from finding its record to saving it
/// (`links.lock`; the file's own write lock is `links.json.lock`).
pub const LINK_LOCK: &str = "links";

/// A device as a kept link sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dev {
    pub platform: Platform,
    /// A simulator's UDID, an AVD's name.
    pub id: String,
    pub name: String,
    pub form_factor: Option<FormFactor>,
    /// An Android XR glasses image (`ai-glasses`), not a headset.
    pub glasses: bool,
    pub running: bool,
}

/// The devices, their copies and the adb server's forwards: the backends, or a fake.
pub(crate) trait RecordHost {
    /// The device `id` (exact, any case) of `platform`; `None` when there is none.
    fn device(&mut self, platform: Platform, id: &str) -> Result<Option<Dev>, String>;
    /// Every device on both platforms: for `links` without a device.
    fn all(&mut self) -> Result<Vec<Dev>, String>;
    /// Every device with its copy ([`RecordHost::read`]), for a listing that asks nothing else of
    /// them ([`views`]); a copy that can't be read is empty, with a warning. A backend that can list
    /// a device and find its file in one pass does so here.
    fn listing(&mut self) -> Result<Vec<(Dev, Vec<Record>)>, String> {
        let mut out = Vec::new();
        for d in self.all()? {
            let copy = self.read(&d).unwrap_or_else(|e| skipped(&d, &e));
            out.push((d, copy));
        }
        Ok(out)
    }
    /// `dev`'s copy as its file has it ([`parse_file`]: only records naming `dev`).
    fn read(&mut self, dev: &Dev) -> Result<Vec<Record>, String>;
    /// Reads `dev`'s copy, applies `change` and writes it back, under the file's lock.
    fn update(&mut self, dev: &Dev, change: &mut dyn FnMut(&mut Vec<Record>)) -> Result<(), String>;
    /// Holds `dev`'s link lock (not its file's: [`RecordHost::update`] takes that) until the guard
    /// drops, so a `link` finds or creates its record and saves it with no other `link` between.
    fn hold(&mut self, dev: &Dev) -> Result<Box<dyn std::any::Any>, String>;
    /// Forwards a free host port to `port` in the running `dev`: the host port.
    fn forward(&mut self, dev: &Dev, port: u16) -> Result<u16, String>;
    /// Whether nothing holds `port` on the host's loopback (another device's forward, a program).
    fn host_port_free(&mut self, port: u16) -> bool {
        std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
    }
    /// Forwards exactly `host_port` to `port` in the running `dev`, refusing (not moving) when the
    /// host port is taken.
    fn forward_at(&mut self, dev: &Dev, host_port: u16, port: u16) -> Result<(), String>;
    fn remove_forward(&mut self, dev: &Dev, host_port: u16) -> Result<(), String>;
    /// The running `dev`'s forwards, (host port, device port) each.
    fn forwards(&mut self, dev: &Dev) -> Result<Vec<(u16, u16)>, String>;
    /// The TCP ports something in the running `dev` listens on.
    fn listening(&mut self, dev: &Dev) -> Result<Vec<u16>, String>;
    /// What the preflight reads of the running Android `dev` (Wear OS links, `wear.rs`).
    fn wear_facts(&mut self, _: &Dev) -> Result<WearFacts, String> {
        Err(NO_WEAR.into())
    }
    /// Bridges the running `watch` to the running `phone` (`sim_android::wear::bridge_with`): the
    /// host port. `saved` is the pair's own, `taken` every other pair's.
    fn wear_bridge(&mut self, _: &Dev, _: &Dev, _: Option<u16>, _: &[u16]) -> Result<u16, String> {
        Err(NO_WEAR.into())
    }
    /// The companion's handshake on the phone for the watch, waiting at most `wait`.
    fn wear_handshake(&mut self, _: &Dev, _: &Dev, _: std::time::Duration) -> Result<Handshake, String> {
        Err(NO_WEAR.into())
    }
    /// What the guests say of a pair bridged on host port `port`; `direct` for an account-free pair
    /// (no companion to look for, the phone's status from its Wearable dump).
    fn wear_observe(&mut self, _: &Dev, _: &Dev, _: u16, _: bool) -> Result<WearSeen, String> {
        Err(NO_WEAR.into())
    }
    /// What the account-free pairing needs of the running phone (`sim_android::wear_direct`).
    fn wear_direct_facts(&mut self, _: &Dev) -> Result<DirectFacts, String> {
        Err(NO_WEAR.into())
    }
    /// Makes the phone's Play services serve watches itself: idempotent.
    fn wear_direct_prepare(&mut self, _: &Dev) -> Result<DirectPrepared, String> {
        Err(NO_WEAR.into())
    }
    /// Waits for the bridged watch and the phone to be connected in both Wearable dumps: the
    /// watch's node.
    fn wear_direct_verify(&mut self, _: &Dev, _: &Dev) -> Result<String, String> {
        Err(NO_WEAR.into())
    }
    /// Takes the phone's serving away (the last account-free pair is gone).
    fn wear_direct_remove(&mut self, _: &Dev) -> Result<DirectRemoved, String> {
        Err(NO_WEAR.into())
    }
    /// What a Play Store phone has for the account-free setup through one debug boot
    /// (`sim_android::wear_debug`), the watch's companion among it.
    fn wear_play_facts(&mut self, _: &Dev, _: &Dev) -> Result<PlayFacts, String> {
        Err(NO_WEAR.into())
    }
    /// Sets a Play phone up to serve watches: a debug boot and a normal one, unless it serves
    /// already. The phone is running again afterwards, on the same adb serial.
    fn wear_play_prepare(&mut self, _: &Dev) -> Result<sim_android::wear_debug::PlayPrepared, String> {
        Err(NO_WEAR.into())
    }
    /// Takes a bridge down on the devices given (`sim_android::wear::unbridge`).
    fn wear_unbridge(&mut self, _: Option<&Dev>, _: Option<&Dev>, _: u16, _: &str, _: &[u16]) -> Result<Unbridged, String> {
        Err(NO_WEAR.into())
    }
    /// Which netsim group the running Android `dev`'s Bluetooth joined at this boot
    /// (`<avd>/simee/netsim.json`); `None` for the built-in controller, or a device that isn't running.
    fn bt_joined(&mut self, _: &Dev) -> Option<sim_core::netsim::Joined> {
        None
    }
    /// The running phone's `dumpsys companiondevice`: its Glasses app's associations.
    fn companion_dump(&mut self, _: &Dev) -> Result<String, String> {
        Err("reading a phone's companion associations runs adb on Android devices".into())
    }
    /// A new link id: `lnk-` and 8 hex digits.
    fn new_id(&mut self) -> Result<String, String>;
    /// Now, ISO 8601 in UTC to the second.
    fn now(&mut self) -> String;
}

/// The records in a member's `links.json` that name `own` (a clone's copied file names its
/// original, so it is ignored), with a warning for each one that doesn't parse.
pub(crate) fn parse_file(text: &str, own: (Platform, &str), file: &str) -> (Vec<Record>, Vec<String>) {
    let (mut links, mut warnings) = (Vec::new(), Vec::new());
    let doc: Value = match serde_json::from_str(text) {
        Ok(doc) => doc,
        Err(e) => return (links, vec![format!("{file}: not JSON, every link in it skipped: {e}")]),
    };
    for (i, raw) in doc["links"].as_array().into_iter().flatten().enumerate() {
        let what = raw["id"].as_str().map_or_else(|| format!("link {}", i + 1), |id| format!("link {id}"));
        match serde_json::from_value::<Record>(raw.clone()).map_err(|e| e.to_string()).and_then(|r| r.check().map(|()| r)) {
            Ok(r) if r.has(own.0, own.1) => links.push(r),
            Ok(_) => {}
            Err(e) => warnings.push(format!("{file}: {what} skipped: {e}")),
        }
    }
    (links, warnings)
}

/// A member's `links.json` with `links`; `None` (no file) when there are none.
pub(crate) fn file_text(links: &[Record]) -> Option<String> {
    if links.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(&json!({ "links": links })).ok().map(|mut t| {
        t.push('\n');
        t
    })
}

/// The ports a `link` call names, by member: `ports: {"<device>": [8080, ...]}`, each key a
/// member's id or name. `None` when the call names none.
fn wanted_ports(p: &Value, devs: &[Dev]) -> Result<Option<Vec<(String, u16)>>, String> {
    let Some(ports) = p.get("ports").filter(|v| !v.is_null()) else { return Ok(None) };
    let Some(ports) = ports.as_object() else {
        return Err("`ports` maps a device to the ports it listens on: {\"<device>\": [8080]}".into());
    };
    let mut out = Vec::new();
    for (key, list) in ports {
        let dev = devs.iter().find(|d| d.id.eq_ignore_ascii_case(key) || d.name == *key).ok_or_else(|| {
            let names: Vec<&str> = devs.iter().map(|d| d.name.as_str()).collect();
            format!("`ports` names `{key}`, which isn't one of the link's devices ({})", names.join(", "))
        })?;
        let list = match list {
            Value::Array(a) => a.clone(),
            one => vec![one.clone()],
        };
        for v in list {
            let port = v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("`ports` for {}: {v} isn't a TCP port (1 to 65535)", dev.name))?;
            if !out.contains(&(dev.id.clone(), port)) {
                out.push((dev.id.clone(), port));
            }
        }
    }
    Ok(Some(out))
}

/// Every copy `devs` hold, merged. A device whose copy can't be read (an AVD whose config doesn't
/// parse, a `.ini` left after its `.avd` was removed) is skipped with a warning, as a record that
/// doesn't parse is: one such device doesn't hide every other link.
fn copies(host: &mut dyn RecordHost, devs: &[Dev]) -> Vec<Record> {
    let mut all = Vec::new();
    for d in devs {
        all.extend(host.read(d).unwrap_or_else(|e| skipped(d, &e)));
    }
    link::merge(all)
}

/// No records, for a device whose copy can't be read (`e`), said on stderr.
pub(crate) fn skipped(d: &Dev, e: &str) -> Vec<Record> {
    eprintln!("simee: {}'s links skipped: {e}", d.name);
    Vec::new()
}

/// The records `dev` is in: its own copy and every peer's, merged. A peer's copy finds a link
/// `dev`'s own copy lost (a write that failed, an iOS `erase` before simee kept the file).
pub(crate) fn of_device(host: &mut dyn RecordHost, dev: &Dev) -> Result<Vec<Record>, String> {
    let mut all = host.read(dev)?;
    all.extend(all_records(host)?);
    Ok(link::merge(all).into_iter().filter(|r| !r.is_tombstone() && r.has(dev.platform, &dev.id)).collect())
}

/// Every link any device holds.
pub(crate) fn every(host: &mut dyn RecordHost) -> Result<Vec<Record>, String> {
    Ok(all_records(host)?.into_iter().filter(|r| !r.is_tombstone()).collect())
}

/// Every record any device holds, tombstones too: what a bridge's port must stay clear of.
pub(crate) fn all_records(host: &mut dyn RecordHost) -> Result<Vec<Record>, String> {
    let devs = host.all()?;
    Ok(copies(host, &devs))
}

/// The record `id` names (any case), or the error naming it.
pub(crate) fn find(host: &mut dyn RecordHost, id: &str) -> Result<Record, String> {
    every(host)?.into_iter().find(|r| r.id.eq_ignore_ascii_case(id)).ok_or_else(|| format!("no link `{id}` (`links` lists them)"))
}

/// The record's members as devices, `None` for one that no longer exists, in its order.
pub(crate) fn members_for(host: &mut dyn RecordHost, r: &Record) -> Result<Vec<(RecordMember, Option<Dev>)>, String> {
    members_of(host, r)
}

fn members_of(host: &mut dyn RecordHost, r: &Record) -> Result<Vec<(RecordMember, Option<Dev>)>, String> {
    let mut out = Vec::new();
    for m in &r.members {
        let dev = match Platform::parse(&m.platform) {
            Some(p) => host.device(p, &m.device)?,
            None => None,
        };
        out.push((m.clone(), dev));
    }
    Ok(out)
}

/// The record's members as devices, or why it is broken (one no longer exists): what linking it
/// again by id needs.
pub(crate) fn existing_members(host: &mut dyn RecordHost, r: &Record) -> Result<Vec<Dev>, String> {
    members_of(host, r)?
        .into_iter()
        .map(|(m, d)| d.ok_or_else(|| format!("link {} is broken: {} no longer exists; `unlink` it", r.id, m.device)))
        .collect()
}

/// Phone first, then the rest as the record has them.
fn phone_first(members: &mut [(RecordMember, Option<Dev>)]) {
    members.sort_by_key(|(m, _)| m.role != Role::Phone.as_str());
}

/// The record as the link object every method returns, its state derived from the members and the
/// forwards saved (`override_state`: what a probe found instead).
fn link_json(host: &mut dyn RecordHost, r: &Record, override_state: Option<(LinkState, String)>) -> Result<Value, String> {
    link_json_with(host, r, override_state, None)
}

/// [`link_json`], with the companion's last state of a handshake this call ran (`progress`): a
/// Wear OS pair's state is read from its guests ([`wear::state`]) and says what a person has to do.
pub(crate) fn link_json_with(
    host: &mut dyn RecordHost,
    r: &Record,
    override_state: Option<(LinkState, String)>,
    progress: Option<&PairingProgress>,
) -> Result<Value, String> {
    let mut members = members_of(host, r)?;
    phone_first(&mut members);
    let (states, unforwarded) = member_states(r, &members);
    let mut needs = None;
    let (state, reason) = match override_state {
        Some(o) => o,
        None if r.mechanism == link::ADB_FORWARD => {
            let (state, reason, n) = wear::state(host, r, &members, progress);
            needs = n;
            (state, reason)
        }
        None if r.mechanism == link::BT_NETSIM => {
            let (state, reason) = link::record_state(&states, &unforwarded);
            if state == LinkState::Active {
                let (s, why) = bt_state(host, r, &members);
                (s, why.unwrap_or(reason))
            } else {
                (state, reason)
            }
        }
        None => link::record_state(&states, &unforwarded),
    };
    let json_members: Vec<Value> = members
        .iter()
        .map(|(m, d)| {
            json!({
                "device": m.device,
                "name": d.as_ref().map(|d| d.name.as_str()),
                "platform": m.platform,
                "role": m.role,
                "running": d.as_ref().is_some_and(|d| d.running),
            })
        })
        .collect();
    let mut out = json!({
        "id": r.id,
        "kind": r.kind,
        "mechanism": r.mechanism,
        "state": state.as_str(),
        "reason": reason,
        "since": r.since,
        // Only a watch pair has an active one among a phone's links.
        "active": null,
        "members": json_members,
    });
    if r.mechanism == link::NET_FORWARD {
        out["forwards"] = json!(r.params.forwards);
    }
    if r.mechanism == link::BT_NETSIM {
        let bt = bluetooth_json(host, r, &members, state);
        out["needs"] = bt["needs"].clone();
        out["bluetooth"] = bt;
    }
    if r.mechanism == link::ADB_FORWARD {
        out["needs"] = json!(needs);
        out["phone_port"] = json!(r.params.phone_port);
        if r.params.direct {
            out["pairing"] = json!("account-free");
        }
    }
    Ok(out)
}

/// Each member as the state rules see it, and the running members' ports no forward was made for
/// ("`name`'s port 8080").
fn member_states<'a>(r: &Record, members: &'a [(RecordMember, Option<Dev>)]) -> (Vec<Member<'a>>, Vec<String>) {
    let states = members
        .iter()
        .map(|(m, d)| match d {
            Some(d) if d.running => Member::Running(&d.name),
            Some(d) => Member::Stopped(&d.name),
            None => Member::Missing(&m.device),
        })
        .collect();
    let unforwarded = r
        .params
        .forwards
        .iter()
        .filter(|f| f.host_port.is_none())
        .filter_map(|f| {
            let d = members.iter().find(|(m, _)| m.device.eq_ignore_ascii_case(&f.device))?.1.as_ref()?;
            d.running.then(|| format!("{}'s port {}", d.name, f.port))
        })
        .collect();
    (states, unforwarded)
}

/// Every link simee keeps, as `devices` lists it per device: the devices listed once, every copy
/// read, and each state derived from the members alone, as `links` derives a kept link's. No guest
/// is asked, so the listing every MCP client polls stays cheap: a Wear OS pair with a device that
/// isn't running is `broken` by its own rule ([`wear::state`]), one whose devices both run is
/// `active` here, and `links` or `link_status` read its guests.
/// `listing` is [`RecordHost::listing`]'s answer.
pub(crate) fn views(host: &mut dyn RecordHost, listing: Vec<(Dev, Vec<Record>)>) -> Result<Vec<link::LinkView>, String> {
    let (devs, copies): (Vec<Dev>, Vec<Vec<Record>>) = listing.into_iter().unzip();
    let mut out = Vec::new();
    for r in link::merge(copies.into_iter().flatten()).into_iter().filter(|r| !r.is_tombstone()) {
        let members: Vec<(RecordMember, Option<Dev>)> = r
            .members
            .iter()
            .map(|m| {
                let platform = Platform::parse(&m.platform);
                let dev = devs.iter().find(|d| Some(d.platform) == platform && d.id.eq_ignore_ascii_case(&m.device));
                (m.clone(), dev.cloned())
            })
            .collect();
        let all_run = members.iter().all(|(_, d)| d.as_ref().is_some_and(|d| d.running));
        let state = if r.mechanism == link::ADB_FORWARD && !all_run {
            wear::state(host, &r, &members, None).0
        } else {
            let (states, unforwarded) = member_states(&r, &members);
            link::record_state(&states, &unforwarded).0
        };
        out.push(link::LinkView {
            id: r.id.clone(),
            kind: r.kind.clone(),
            mechanism: r.mechanism.clone(),
            state,
            members: r.members.clone(),
        });
    }
    Ok(out)
}

/// A `bt-netsim` link whose members all run: `active` once each one's Bluetooth joined the link's
/// group ([`link::bt_netsim_state`]).
fn bt_state(host: &mut dyn RecordHost, r: &Record, members: &[(RecordMember, Option<Dev>)]) -> (LinkState, Option<String>) {
    let joined: Vec<(String, bool, Option<String>)> =
        members.iter().filter_map(|(_, d)| d.as_ref()).map(|d| (d.name.clone(), d.running, host.bt_joined(d).map(|j| j.group))).collect();
    let bt: Vec<link::BtMember<'_>> =
        joined.iter().map(|(name, running, group)| link::BtMember { name, running: *running, group: group.as_deref() }).collect();
    link::bt_netsim_state(&r.id, &bt)
}

/// What a `bt-netsim` link's `bluetooth` says: the group, each member's address in it, whether the
/// phone's Glasses app has paired them, and what a person still has to do.
fn bluetooth_json(host: &mut dyn RecordHost, r: &Record, members: &[(RecordMember, Option<Dev>)], state: LinkState) -> Value {
    let mut each = Vec::new();
    let mut glasses: Option<(String, Option<String>)> = None;
    let mut phone: Option<Dev> = None;
    for (m, d) in members {
        let j = d.as_ref().filter(|d| d.running).and_then(|d| host.bt_joined(d)).filter(|j| j.group == r.id);
        if m.role == Role::Phone.as_str() {
            phone = d.clone();
        } else if let Some(d) = d {
            glasses = Some((d.name.clone(), j.as_ref().map(|j| j.address.clone())));
        }
        each.push(json!({"device": m.device, "joined": j.is_some(), "address": j.as_ref().map(|j| j.address.clone())}));
    }
    let paired = match (state, &phone, &glasses) {
        (LinkState::Active, Some(p), Some((_, Some(addr)))) => {
            host.companion_dump(p).ok().map(|dump| link::glasses_associated(&dump, addr))
        }
        _ => None,
    };
    let needs = match (state, paired, &glasses) {
        (LinkState::Active, Some(false), Some((name, _))) => json!(link::glasses_pairing_steps(name)),
        _ => Value::Null,
    };
    json!({"group": r.id, "members": each, "paired": paired, "needs": needs})
}

/// `link` for devices whose kind `plan` found is one simee keeps (`headset-phone`): the link the
/// members already make, set up again, or a new one. Nothing changes before every check passed;
/// a forward this call added is removed again when a later step fails.
pub(crate) fn link(host: &mut dyn RecordHost, kind: LinkKind, devs: &[Dev], roles: &[Role], p: &Value) -> Result<Value, String> {
    if !matches!(kind, LinkKind::HeadsetPhone | LinkKind::Network) {
        return Err(format!("{} links aren't kept yet: only headset-phone (#535) and network (#427)", kind.as_str()));
    }
    if opt_bool(p, "active")?.is_some() {
        return Err(format!("`active` picks a phone's active watch: a {} link has none", kind.as_str()));
    }
    let mechanism = if kind == LinkKind::Network {
        let platforms: Vec<Platform> = devs.iter().map(|d| d.platform).collect();
        link::network_mechanism(&platforms)
    } else {
        let glasses = devs.iter().find(|d| d.glasses).map(|d| d.name.as_str());
        link::headset_mechanism(devs[0].platform, glasses)?
    };
    let wanted = wanted_ports(p, devs)?;
    // A simulator listens on the host's own network: there is nothing of its to forward.
    if mechanism == link::NET_FORWARD
        && let Some(sim) = wanted.iter().flatten().find_map(|(id, _)| devs.iter().find(|d| d.id == *id && d.platform == Platform::Ios))
    {
        return Err(format!(
            "{} is an iOS simulator, on the host's own network: a port it listens on is 127.0.0.1:<port> to the other \
             simulators and 10.0.2.2:<port> to an Android member, with nothing to forward. `ports` is for Android members",
            sim.name
        ));
    }
    if mechanism == link::BT_NETSIM && wanted.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err("Android XR glasses and their phone share Bluetooth (bt-netsim), not forwarded ports: leave out `ports`".into());
    }
    if mechanism == link::HOST_NETWORK && wanted.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err("iOS simulators share the host's network, so there is nothing to forward: a port one listens on is \
                    127.0.0.1:<port> in the other. `ports` is for Android members"
            .into());
    }
    let ids: Vec<(Platform, &str)> = devs.iter().map(|d| (d.platform, d.id.as_str())).collect();
    // Two `link` calls on the same members would each find no record and make one: hold every
    // member's link lock, in `save`'s order, from the reads to the save.
    let mut _held = Vec::new();
    for d in sorted(devs) {
        _held.push(host.hold(d)?);
    }
    let mut each = Vec::new();
    for d in devs {
        each.push(host.read(d)?);
    }
    let found = link::merge(each.iter().flatten().cloned())
        .into_iter()
        .find(|r| !r.is_tombstone() && r.kind == kind.as_str() && r.same_members(&ids));
    if mechanism == link::BT_NETSIM
        && let Some(i) = roles.iter().position(|r| *r == Role::Phone)
        && let Some(g) = devs.iter().find(|d| d.glasses)
    {
        let merged = link::merge(each.iter().flatten().cloned());
        if let Some(other) = link::glasses_phone_conflict(&merged, (devs[i].platform, &devs[i].id), (g.platform, &g.id)) {
            let with = other.member_with_role(Role::Headset).map_or("other glasses", |m| m.device.as_str());
            return Err(format!(
                "{} is already linked to {with} ({}): a phone has one glasses link; `unlink` it first",
                devs[i].name, other.id
            ));
        }
    }
    // A member whose copy is missing or older (a write that failed) gets the winner back.
    let in_step = found.as_ref().is_some_and(|f| each.iter().all(|copy| copy.iter().any(|r| r.id == f.id && r.rev == f.rev)));
    let before = found.clone();
    let mut record = match found {
        Some(r) => r,
        None => Record {
            id: host.new_id()?,
            kind: kind.as_str().into(),
            mechanism: mechanism.into(),
            rev: 0,
            members: devs
                .iter()
                .zip(roles)
                .map(|(d, r)| RecordMember { platform: d.platform.as_str().into(), device: d.id.clone(), role: r.as_str().into() })
                .collect(),
            params: Default::default(),
            since: None,
        },
    };
    record.mechanism = mechanism.into();
    let added = establish(host, &mut record, devs, wanted)?;
    let changed = before.as_ref() != Some(&record);
    if changed {
        record.rev += 1;
        record.since = Some(host.now());
    }
    if (changed || !in_step)
        && let Err((any_saved, e)) = save(host, &record, devs)
    {
        // Saved nowhere: nothing records the forwards, so they go. Saved with one member, the
        // link exists and holds them; linking again writes the other copy.
        if !any_saved {
            for (dev, host_port) in added {
                let _ = host.remove_forward(&devs[dev], host_port);
            }
        }
        return Err(e);
    }
    Ok(json!({"link": link_json(host, &record, None)?}))
}

/// Sets up the forwards `wanted` asks for (or the record has, when the call names none) on the
/// members that run, keeping the ones the adb server still has, and removes those no longer
/// wanted: the forwards it added, (member index, host port) each.
fn establish(
    host: &mut dyn RecordHost,
    r: &mut Record,
    devs: &[Dev],
    wanted: Option<Vec<(String, u16)>>,
) -> Result<Vec<(usize, u16)>, String> {
    let want = wanted.unwrap_or_else(|| r.params.forwards.iter().map(|f| (f.device.clone(), f.port)).collect());
    let dev_of = |id: &str| devs.iter().position(|d| d.id.eq_ignore_ascii_case(id));
    let mut live: Vec<Option<Vec<(u16, u16)>>> = vec![None; devs.len()];
    let mut added: Vec<(usize, u16)> = Vec::new();
    let mut next = Vec::new();
    let result = (|| -> Result<(), String> {
        for (device, port) in &want {
            let i = dev_of(device).ok_or_else(|| format!("{device} isn't a member"))?;
            let dev = &devs[i];
            let old = r.params.forwards.iter().find(|f| f.device.eq_ignore_ascii_case(device) && f.port == *port).and_then(|f| f.host_port);
            let host_port = if dev.running {
                if live[i].is_none() {
                    live[i] = Some(host.forwards(dev)?);
                }
                match old {
                    Some(h) if live[i].as_ref().is_some_and(|l| l.contains(&(h, *port))) => Some(h),
                    // Dropped (a reboot, an adb server restart): the peer dials the saved host port,
                    // so it is forwarded again as it was, or the link is broken, never moved.
                    Some(h) => {
                        host.forward_at(dev, h, *port).map_err(|e| {
                            format!(
                                "link {} is broken: {}'s port {port} can't be forwarded on its saved host port {h} (the peer dials it): {e}; \
                                 free the port, or `unlink` and `link` these devices again for a new one",
                                r.id, dev.name
                            )
                        })?;
                        added.push((i, h));
                        Some(h)
                    }
                    None => {
                        let h = host.forward(dev, *port).map_err(|e| format!("forwarding {}'s port {port}: {e}", dev.name))?;
                        added.push((i, h));
                        Some(h)
                    }
                }
            } else {
                // The adb server drops a device's forwards when it shuts down.
                None
            };
            next.push(Forward { device: dev.id.clone(), port: *port, host_port });
        }
        Ok(())
    })();
    if let Err(e) = result {
        for (i, h) in added {
            let _ = host.remove_forward(&devs[i], h);
        }
        return Err(e);
    }
    for f in &r.params.forwards {
        let kept = next.iter().any(|n| n.device.eq_ignore_ascii_case(&f.device) && n.port == f.port);
        if let (false, Some(h), Some(i)) = (kept, f.host_port, dev_of(&f.device))
            && devs[i].running
        {
            // Only a forward the adb server still has as this one: after a reboot the host port
            // may be another forward's. Best effort: the next boot drops it anyway.
            if live[i].is_none() {
                live[i] = host.forwards(&devs[i]).ok();
            }
            if live[i].as_ref().is_some_and(|l| l.contains(&(h, f.port))) {
                let _ = host.remove_forward(&devs[i], h);
            }
        }
    }
    r.params.forwards = next;
    Ok(added)
}

/// What a boot, a start or a server's start owes the saved `net-forward` links (`member_booted`,
/// docs/design/device-links.md): the adb server drops a device's forwards when it shuts down or
/// restarts, so a forward whose member runs and that the adb server no longer has is made again
/// on its saved host port, the one the peer dials. A host port that can't be had again (another
/// forward or program holds it) is not replaced by another: the link is reported broken, and
/// `link_status` says so while another forward holds the port. A forward that never had a host
/// port (its member was shut down when linked) gets a new one, saved with a higher `rev`.
/// A link with a member that no longer exists is said once per `stale` (the caller keeps it for
/// the process), not on every boot. One line for each thing done or failed; nothing here fails
/// the caller.
pub(crate) fn reconcile_forwards(host: &mut dyn RecordHost, stale: &mut std::collections::BTreeSet<String>) -> Vec<String> {
    let mut said = Vec::new();
    let Ok(records) = every(host) else { return said };
    for r in records.iter().filter(|r| r.mechanism == link::NET_FORWARD && !r.is_tombstone()) {
        match members_of(host, r) {
            Ok(members) => {
                if let Some((m, _)) = members.iter().find(|(_, d)| d.is_none()) {
                    if stale.insert(format!("{} {}", r.id, m.device)) {
                        said.push(format!("link {} is stale: {} no longer exists; `unlink` it", r.id, m.device));
                    }
                    continue;
                }
                stale.retain(|k| !k.starts_with(&format!("{} ", r.id)));
            }
            Err(e) => {
                said.push(format!("reading link {}'s members failed: {e}", r.id));
                continue;
            }
        }
        match reforward(host, r) {
            Ok(lines) => said.extend(lines),
            Err(e) => said.push(format!("forwarding link {}'s ports again failed: {e}", r.id)),
        }
    }
    said
}

/// Makes `r`'s gone forwards again on its running members: each on its saved host port.
fn reforward(host: &mut dyn RecordHost, r: &Record) -> Result<Vec<String>, String> {
    let devs = existing_members(host, r)?;
    if !r.params.forwards.iter().any(|f| devs.iter().any(|d| d.running && d.id.eq_ignore_ascii_case(&f.device))) {
        return Ok(Vec::new());
    }
    let mut _held = Vec::new();
    for d in sorted(&devs) {
        _held.push(host.hold(d)?);
    }
    // Under the locks, the record as the members have it now: a `link` or an `unlink` may have run.
    let mut each = Vec::new();
    for d in &devs {
        each.push(host.read(d)?);
    }
    let Some(mut r) = link::merge(each.iter().flatten().cloned()).into_iter().find(|m| m.id == r.id && !m.is_tombstone()) else {
        return Ok(Vec::new());
    };
    let mut live: Vec<Option<Vec<(u16, u16)>>> = vec![None; devs.len()];
    let mut said = Vec::new();
    let mut new_ports: Vec<(usize, u16)> = Vec::new();
    let mut failed = Ok(());
    for f in &mut r.params.forwards {
        let Some(i) = devs.iter().position(|d| d.id.eq_ignore_ascii_case(&f.device)).filter(|i| devs[*i].running) else { continue };
        let dev = &devs[i];
        if live[i].is_none() {
            match host.forwards(dev) {
                Ok(list) => live[i] = Some(list),
                Err(e) => {
                    // Forwards made above this one are taken back down below, not left behind.
                    failed = Err(format!("adb forward --list for {} failed: {e}", dev.name));
                    break;
                }
            }
        }
        match f.host_port {
            Some(h) if live[i].as_ref().is_some_and(|l| l.contains(&(h, f.port))) => {}
            Some(h) => match host.forward_at(dev, h, f.port) {
                Ok(()) => said.push(format!("forwarded {}:{} on its saved host port {h} again", dev.name, f.port)),
                Err(e) => said.push(format!(
                    "link {} is broken: {}'s port {} can't be forwarded on its saved host port {h} (the peer dials it): {e}",
                    r.id, dev.name, f.port
                )),
            },
            None => match host.forward(dev, f.port) {
                Ok(h) => {
                    new_ports.push((i, h));
                    said.push(format!("{}:{} is 127.0.0.1:{h} on the host", dev.name, f.port));
                    f.host_port = Some(h);
                }
                Err(e) => {
                    failed = Err(format!("forwarding {}'s port {}: {e}", dev.name, f.port));
                    break;
                }
            },
        }
    }
    let undo = |host: &mut dyn RecordHost, ports: Vec<(usize, u16)>| {
        for (i, h) in ports {
            let _ = host.remove_forward(&devs[i], h);
        }
    };
    if let Err(e) = failed {
        undo(host, new_ports);
        return Err(e);
    }
    if !new_ports.is_empty() {
        r.rev += 1;
        if let Err((any_saved, e)) = save(host, &r, &devs) {
            if !any_saved {
                undo(host, new_ports);
            }
            return Err(e);
        }
    }
    Ok(said)
}

/// Writes `r` into every member's copy, in sorted member order (so two calls take the locks in
/// the same order), replacing the one there. A failure says whether any copy was written.
pub(crate) fn save(host: &mut dyn RecordHost, r: &Record, devs: &[Dev]) -> Result<(), (bool, String)> {
    let (mut saved, mut failed) = (Vec::new(), Vec::new());
    for d in sorted(devs) {
        let mut change = |links: &mut Vec<Record>| {
            links.retain(|l| l.id != r.id);
            links.push(r.clone());
        };
        match host.update(d, &mut change) {
            Ok(()) => saved.push(d.name.as_str()),
            Err(e) => failed.push(format!("{}: {e}", d.name)),
        }
    }
    match (saved.is_empty(), failed.is_empty()) {
        (_, true) => Ok(()),
        (true, false) => Err((false, format!("link {} wasn't saved: {}", r.id, failed.join("; ")))),
        (false, false) => Err((
            true,
            format!("link {} was saved with {} but not with {}: `link` the devices again", r.id, saved.join(" and "), failed.join("; ")),
        )),
    }
}

/// A member's forwards as `adb forward --list` has them, (host port, device port) each.
type Live = Result<Vec<(u16, u16)>, String>;

/// `devs` in the one order every call takes their locks in: platform, then id in any case.
pub(crate) fn sorted(devs: &[Dev]) -> Vec<&Dev> {
    let mut order: Vec<&Dev> = devs.iter().collect();
    order.sort_by(|a, b| (a.platform.as_str(), a.id.to_ascii_lowercase()).cmp(&(b.platform.as_str(), b.id.to_ascii_lowercase())));
    order
}

/// `unlink` of records: removes each one's forwards (on the members that run) and every member's
/// copy. The ids unlinked, and one teardown entry per record (`error` when a step failed).
///
/// A step that can't run for a record (a member that can't be listed, a lock that times out) stops
/// the rest: the `Err` carries what the earlier records already did along with the error.
pub(crate) fn unlink(host: &mut dyn RecordHost, targets: &[Record]) -> Result<(Vec<Value>, Vec<Value>), Partial> {
    let (mut unlinked, mut teardown) = (Vec::new(), Vec::new());
    match unlink_each(host, targets, &mut unlinked, &mut teardown) {
        Ok(()) => Ok((unlinked, teardown)),
        Err(error) => Err(Partial { unlinked, teardown, error }),
    }
}

/// An unlink that stopped partway: the records it finished and why it stopped.
#[derive(Debug)]
pub(crate) struct Partial {
    pub unlinked: Vec<Value>,
    pub teardown: Vec<Value>,
    pub error: String,
}

fn unlink_each(host: &mut dyn RecordHost, targets: &[Record], unlinked: &mut Vec<Value>, teardown: &mut Vec<Value>) -> Result<(), String> {
    for r in targets {
        let members = members_of(host, r)?;
        // A reconcile rebuilding this record's bridge holds these locks too: hold them from here
        // to the last copy removed, and read the record again, so an unlink after the reconcile
        // takes down the bridge it made, on the port it kept.
        let devs: Vec<Dev> = members.iter().filter_map(|(_, d)| d.clone()).collect();
        let _held: Vec<_> = sorted(&devs).into_iter().map(|d| host.hold(d)).collect::<Result<_, _>>()?;
        let Some(r) = every(host)?.into_iter().find(|c| c.id == r.id) else {
            // Another unlink removed it first.
            unlinked.push(json!(r.id));
            teardown.push(json!({"id": r.id}));
            continue;
        };
        let r = &r;
        let members = members_of(host, r)?;
        if r.mechanism == link::ADB_FORWARD {
            let (done, errors) = wear::unlink(host, r, &members);
            if done {
                unlinked.push(json!(r.id));
            }
            let mut entry = json!({"id": r.id});
            if !errors.is_empty() {
                entry["error"] = json!(errors.join("; "));
            }
            teardown.push(entry);
            continue;
        }
        let mut errors = Vec::new();
        // Each running member's forwards, read once: a saved host port the adb server no longer
        // has as this forward (a reboot dropped it, maybe another forward has the port now) is
        // left alone.
        let mut live: Vec<Option<Live>> = vec![None; members.len()];
        for f in &r.params.forwards {
            let Some(h) = f.host_port else { continue };
            let Some(i) = members.iter().position(|(m, _)| m.device.eq_ignore_ascii_case(&f.device)) else { continue };
            let Some(dev) = members[i].1.as_ref().filter(|d| d.running) else { continue };
            let now = live[i].get_or_insert_with(|| host.forwards(dev));
            match now {
                Ok(l) if !l.contains(&(h, f.port)) => continue,
                Ok(_) => {}
                Err(e) => {
                    errors.push(format!("{}'s forwards (adb forward --list): {e}", dev.name));
                    continue;
                }
            }
            if let Err(e) = host.remove_forward(dev, h) {
                errors.push(format!("removing {}'s forward tcp:{h}: {e}", dev.name));
            }
        }
        let mut removed = 0;
        let existing: Vec<&Dev> = members.iter().filter_map(|(_, d)| d.as_ref()).collect();
        for dev in &existing {
            match host.update(dev, &mut |links: &mut Vec<Record>| links.retain(|l| l.id != r.id)) {
                Ok(()) => removed += 1,
                Err(e) => errors.push(format!("{}'s copy: {e}", dev.name)),
            }
        }
        if removed > 0 || existing.is_empty() {
            unlinked.push(json!(r.id));
        }
        let mut entry = json!({"id": r.id});
        if !errors.is_empty() {
            entry["error"] = json!(errors.join("; "));
        }
        teardown.push(entry);
    }
    Ok(())
}

/// `links` of records (of `device`, of `kind`, in `state`), the state derived from the members.
pub(crate) fn links(
    host: &mut dyn RecordHost,
    device: Option<&Dev>,
    kind: Option<LinkKind>,
    state: Option<LinkState>,
) -> Result<Vec<Value>, String> {
    let records = match device {
        Some(d) => of_device(host, d)?,
        None => every(host)?,
    };
    let mut out = Vec::new();
    for r in records.iter().filter(|r| kind.is_none_or(|k| r.kind == k.as_str())) {
        let l = link_json(host, r, None)?;
        if state.is_none_or(|s| l["state"] == s.as_str()) {
            out.push(l);
        }
    }
    Ok(out)
}

/// `link_status` of a record: each member exists and runs, and for `net-forward` each forward is
/// still the adb server's and something listens on its port. A forward gone, or a port nothing
/// listens on yet, leaves the link `pending` with that as its reason; a gone forward whose host
/// port something else now holds (probed by binding it) leaves it `broken`: the peer dials that
/// port, which `link` never replaces by another.
pub(crate) fn status(host: &mut dyn RecordHost, r: &Record) -> Result<Value, String> {
    if r.mechanism == link::ADB_FORWARD {
        return wear::status(host, r);
    }
    let mut members = members_of(host, r)?;
    phone_first(&mut members);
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
        let running = d.as_ref().is_some_and(|d| d.running);
        checks.push(check(format!("{} running", m.role), running, if running { "booted" } else { "shut down" }.into()));
    }
    let mut failed: Option<String> = None;
    let mut broken = false;
    if r.mechanism == link::BT_NETSIM {
        for (_, d) in &members {
            let Some(d) = d.as_ref().filter(|d| d.running) else { continue };
            let (ok, detail) = match host.bt_joined(d) {
                Some(j) if j.group == r.id => {
                    (true, format!("{} is {} on netsimd pid {} (instance {}, port {})", d.name, j.address, j.pid, j.instance, j.tcp_port))
                }
                Some(j) => (false, format!("{} joined netsim group {}, not this link's: restart it to join {}", d.name, j.group, r.id)),
                None => (false, format!("{} runs with the built-in controller: restart it to join netsim group {}", d.name, r.id)),
            };
            if !ok && failed.is_none() {
                failed = Some(detail.clone());
            }
            checks.push(check(format!("{} on the link's Bluetooth", d.name), ok, detail));
        }
    }
    if r.mechanism == link::HOST_NETWORK {
        checks.push(check(
            "host network".into(),
            true,
            "iOS simulators share the host's network: a port one listens on is 127.0.0.1:<port> in the other".into(),
        ));
    }
    for f in &r.params.forwards {
        let Some((_, Some(dev))) = members.iter().find(|(m, _)| m.device.eq_ignore_ascii_case(&f.device)) else { continue };
        let (name, port) = (&dev.name, f.port);
        if !dev.running {
            checks.push(check(format!("forward {name}:{port}"), false, format!("{name} is shut down")));
            continue;
        }
        let (ok, detail) = match (f.host_port, host.forwards(dev)) {
            (_, Err(e)) => (false, format!("adb forward --list failed: {e}")),
            (None, Ok(_)) => (false, format!("{name}'s port {port} isn't forwarded: `link` the devices again to forward it")),
            (Some(h), Ok(live)) if live.contains(&(h, port)) => {
                (true, format!("127.0.0.1:{h} on the host, 10.0.2.2:{h} from the other device, reaches {name}'s port {port}"))
            }
            (Some(h), Ok(_)) if !host.host_port_free(h) => {
                broken = true;
                (
                    false,
                    format!(
                        "host port {h} is taken (another forward or a program), so {name}'s port {port} can't be reached on the port the peer dials: \
                         free it, or `unlink` and `link` these devices again for a new port"
                    ),
                )
            }
            (Some(h), Ok(_)) => (
                false,
                format!(
                    "tcp:{h} to {name}'s port {port} is gone (a reboot or an adb server restart drops forwards): the next boot of a member, or `link` on the devices, forwards it again on the same host port"
                ),
            ),
        };
        if !ok && failed.is_none() {
            failed = Some(detail.clone());
        }
        checks.push(check(format!("forward {name}:{port}"), ok, detail));
        let (ok, detail) = match host.listening(dev) {
            Ok(ports) if ports.contains(&port) => (true, format!("something in {name} listens on {port}")),
            Ok(_) => (false, format!("nothing in {name} listens on {port} yet")),
            Err(e) => (false, format!("reading {name}'s sockets failed: {e}")),
        };
        if !ok && failed.is_none() {
            failed = Some(detail.clone());
        }
        checks.push(check(format!("{name} listens on {port}"), ok, detail));
    }
    let derived = link_json(host, r, None)?;
    let probed = match failed {
        Some(why) if derived["state"] == LinkState::Active.as_str() => {
            Some((if broken { LinkState::Broken } else { LinkState::Pending }, why))
        }
        _ => None,
    };
    let l = if probed.is_some() { link_json(host, r, probed)? } else { derived };
    Ok(json!({"link": l, "checks": checks}))
}

/// Whether `id` is a kept link's (`lnk-…`) rather than a CoreSimulator pair's UUID.
pub(crate) fn is_record_id(id: &str) -> bool {
    id.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("lnk-"))
}

/// The `kind` a call names, if any.
pub(crate) fn opt_kind(p: &Value) -> Result<Option<LinkKind>, String> {
    str_param(p, "kind").map(LinkKind::parse).transpose()
}

/// A scripted [`RecordHost`]: devices on both platforms, each one's `links.json` as text (read
/// and written through [`parse_file`] and [`file_text`], as the real files are), the adb server's
/// forwards and what each device listens on.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;

    use sim_core::wear::COMPANION_PORT;

    use super::*;

    #[derive(Default)]
    pub(crate) struct FakeRecords {
        pub devs: Vec<Dev>,
        /// `links.json` by `platform:id`.
        pub files: BTreeMap<String, String>,
        /// The adb server's forwards: (device id, host port, device port).
        pub forwards: Vec<(String, u16, u16)>,
        pub listening: BTreeMap<String, Vec<u16>>,
        /// Every forward added or removed and every file written, in order.
        pub calls: Vec<String>,
        /// Every member whose link lock a `link` took, in order.
        pub held: Vec<String>,
        /// The devices whose link lock times out.
        pub refuse_hold: Vec<String>,
        /// Host ports some program other than adb listens on.
        pub taken: Vec<u16>,
        /// Which netsim group each device's Bluetooth joined, by id.
        pub joined: BTreeMap<String, sim_core::netsim::Joined>,
        /// Each phone's `dumpsys companiondevice`, by id.
        pub companion: BTreeMap<String, String>,
        /// The devices whose `adb forward --list` fails.
        pub refuse_list: Vec<String>,
        /// What adding a forward fails with.
        pub refuse_forward: Option<String>,
        /// The devices whose copies can't be written.
        pub refuse_update: Vec<String>,
        /// The devices whose copies can't be read (an AVD whose config doesn't parse).
        pub refuse_read: Vec<String>,
        next_port: u16,
        next_id: u32,
        /// Wear OS: the watches' reverses, (device id, host port).
        pub reverses: Vec<(String, u16)>,
        /// Wear OS: a device's preflight facts; devices not here are a fine API 34 with Play.
        pub facts: BTreeMap<String, WearFacts>,
        /// Wear OS: what the next handshake ends with; `None` is a pairing that succeeds.
        pub handshake: Option<Result<(Vec<PairingProgress>, sim_android::wear::End), String>>,
        /// Wear OS: (phone id, node) the phone's status lists connected.
        pub connected: Vec<(String, String)>,
        /// Wear OS: the watches' nodes, by device id (set by a handshake).
        pub nodes: BTreeMap<String, String>,
        /// Wear OS: every bridge, handshake and unbridge asked for, in order.
        pub wear_calls: Vec<String>,
        /// Wear OS, account-free: a phone's facts; phones not here are rooted, with sqlite3 and the Wearable module.
        pub direct_facts: BTreeMap<String, DirectFacts>,
        /// Wear OS, account-free: the phones whose Play services serve watches now (the row is in).
        pub serving: Vec<String>,
        /// Wear OS, account-free: what the next verify fails with.
        pub direct_fail: Option<String>,
        /// Wear OS, account-free: what the next prepare fails with.
        pub prepare_fail: Option<String>,
        /// Wear OS, Play phones: their facts; phones not here have the watch's companion installed.
        pub play_facts: BTreeMap<String, PlayFacts>,
        /// Each `wear_observe`: what a guest was asked.
        pub observed: Vec<String>,
    }

    pub(crate) fn key(platform: Platform, id: &str) -> String {
        format!("{}:{}", platform.as_str(), id.to_ascii_lowercase())
    }

    impl FakeRecords {
        pub fn with(devs: &[(Platform, &str, FormFactor, bool)]) -> FakeRecords {
            let devs = devs
                .iter()
                .map(|(platform, id, form_factor, running)| Dev {
                    platform: *platform,
                    id: (*id).into(),
                    name: (*id).into(),
                    form_factor: Some(*form_factor),
                    glasses: false,
                    running: *running,
                })
                .collect();
            FakeRecords { devs, ..FakeRecords::default() }
        }

        /// The same devices and files after a server restart: the adb server's forwards, the
        /// guests' reverses and pairing state, and the call log are gone.
        pub fn restarted(self) -> FakeRecords {
            FakeRecords { devs: self.devs, files: self.files, ..FakeRecords::default() }
        }

        pub fn dev_mut(&mut self, id: &str) -> &mut Dev {
            self.devs.iter_mut().find(|d| d.id == id).expect("a fake device")
        }

        /// The copy `id` holds, as its file has it.
        pub fn copy(&self, platform: Platform, id: &str) -> Vec<Record> {
            self.files.get(&key(platform, id)).map(|t| parse_file(t, (platform, id), "fake").0).unwrap_or_default()
        }

        pub fn changes(&self) -> Vec<&str> {
            self.calls.iter().map(String::as_str).filter(|c| !c.starts_with("write")).collect()
        }
    }

    impl RecordHost for FakeRecords {
        fn device(&mut self, platform: Platform, id: &str) -> Result<Option<Dev>, String> {
            Ok(self.devs.iter().find(|d| d.platform == platform && d.id.eq_ignore_ascii_case(id)).cloned())
        }
        fn all(&mut self) -> Result<Vec<Dev>, String> {
            Ok(self.devs.clone())
        }
        fn read(&mut self, dev: &Dev) -> Result<Vec<Record>, String> {
            if self.refuse_read.contains(&dev.id) {
                return Err(format!("{}'s config can't be read", dev.name));
            }
            Ok(self.copy(dev.platform, &dev.id))
        }
        fn update(&mut self, dev: &Dev, change: &mut dyn FnMut(&mut Vec<Record>)) -> Result<(), String> {
            if self.refuse_update.contains(&dev.id) {
                return Err("read-only file system".into());
            }
            let mut links = self.copy(dev.platform, &dev.id);
            change(&mut links);
            self.calls.push(format!("write {}", dev.id));
            match file_text(&links) {
                Some(text) => self.files.insert(key(dev.platform, &dev.id), text),
                None => self.files.remove(&key(dev.platform, &dev.id)),
            };
            Ok(())
        }
        fn hold(&mut self, dev: &Dev) -> Result<Box<dyn std::any::Any>, String> {
            if self.refuse_hold.contains(&dev.id) {
                return Err(format!("{}: timed out waiting for the link lock", dev.id));
            }
            self.held.push(dev.id.clone());
            Ok(Box::new(()))
        }
        fn forward(&mut self, dev: &Dev, port: u16) -> Result<u16, String> {
            assert!(dev.running && dev.platform == Platform::Android, "forwards only on a running Android device");
            if let Some(e) = &self.refuse_forward {
                return Err(e.clone());
            }
            let host = 41001 + self.next_port;
            self.next_port += 1;
            self.forwards.push((dev.id.clone(), host, port));
            self.calls.push(format!("forward {} {port} -> {host}", dev.id));
            Ok(host)
        }
        fn host_port_free(&mut self, port: u16) -> bool {
            !self.forwards.iter().any(|(_, h, _)| *h == port) && !self.taken.contains(&port)
        }
        fn forward_at(&mut self, dev: &Dev, host_port: u16, port: u16) -> Result<(), String> {
            assert!(dev.running && dev.platform == Platform::Android, "forwards only on a running Android device");
            if self.forwards.iter().any(|(_, h, _)| *h == host_port) || self.taken.contains(&host_port) {
                return Err(format!("adb: error: cannot rebind existing socket (tcp:{host_port})"));
            }
            self.forwards.push((dev.id.clone(), host_port, port));
            self.calls.push(format!("forward {} {port} -> {host_port} (saved)", dev.id));
            Ok(())
        }
        fn remove_forward(&mut self, dev: &Dev, host_port: u16) -> Result<(), String> {
            self.forwards.retain(|(_, h, _)| *h != host_port);
            self.calls.push(format!("remove {} {host_port}", dev.id));
            Ok(())
        }
        fn forwards(&mut self, dev: &Dev) -> Result<Vec<(u16, u16)>, String> {
            if self.refuse_list.contains(&dev.id) {
                return Err("adb: device offline".into());
            }
            Ok(self.forwards.iter().filter(|(d, ..)| *d == dev.id).map(|(_, h, g)| (*h, *g)).collect())
        }
        fn listening(&mut self, dev: &Dev) -> Result<Vec<u16>, String> {
            Ok(self.listening.get(&dev.id).cloned().unwrap_or_default())
        }
        fn wear_facts(&mut self, dev: &Dev) -> Result<WearFacts, String> {
            Ok(self.facts.get(&dev.id).cloned().unwrap_or(WearFacts { api: 34, play_store: true, gms: Some(244_000_000) }))
        }
        fn wear_bridge(&mut self, phone: &Dev, watch: &Dev, saved: Option<u16>, taken: &[u16]) -> Result<u16, String> {
            let used: Vec<u16> = self.forwards.iter().map(|(_, h, _)| *h).collect();
            let ours = |s: &Self, p: u16| s.forwards.contains(&(phone.id.clone(), p, COMPANION_PORT));
            let port = match saved {
                Some(p) if !taken.contains(&p) && (ours(self, p) || !used.contains(&p)) => p,
                _ => (49152..).find(|p| !taken.contains(p) && !used.contains(p)).expect("a free port"),
            };
            if !ours(self, port) {
                self.forwards.push((phone.id.clone(), port, COMPANION_PORT));
            }
            self.reverses.retain(|(d, _)| *d != watch.id);
            self.reverses.push((watch.id.clone(), port));
            self.wear_calls.push(format!("bridge {} {} {port}", phone.id, watch.id));
            Ok(port)
        }
        fn wear_handshake(&mut self, phone: &Dev, watch: &Dev, _: std::time::Duration) -> Result<Handshake, String> {
            self.wear_calls.push(format!("handshake {} {}", phone.id, watch.id));
            let (progress, end) = self.handshake.take().unwrap_or_else(|| {
                let done = vec![PairingProgress::Started, PairingProgress::Pairing, PairingProgress::Success];
                Ok((done, sim_android::wear::End::Finished(PairingProgress::Success)))
            })?;
            let node = format!("{}-node", watch.id);
            self.nodes.insert(watch.id.clone(), node.clone());
            if end == sim_android::wear::End::Finished(PairingProgress::Success) {
                self.connected.push((phone.id.clone(), node.clone()));
            }
            Ok(Handshake { companion: sim_core::wear::PIXEL_COMPANION.into(), node, progress, end })
        }
        fn wear_direct_facts(&mut self, dev: &Dev) -> Result<DirectFacts, String> {
            Ok(self.direct_facts.get(&dev.id).cloned().unwrap_or(DirectFacts {
                play_store: false,
                gms: true,
                root: true,
                sqlite: true,
                wearable_module: true,
            }))
        }
        fn wear_direct_prepare(&mut self, phone: &Dev) -> Result<DirectPrepared, String> {
            if let Some(e) = &self.prepare_fail {
                return Err(e.clone());
            }
            let already = self.serving.contains(&phone.id);
            if !already {
                self.serving.push(phone.id.clone());
            }
            self.wear_calls.push(format!("prepare {}", phone.id));
            Ok(DirectPrepared { already, row_added: !already, restarted: !already })
        }
        fn wear_direct_verify(&mut self, phone: &Dev, watch: &Dev) -> Result<String, String> {
            self.wear_calls.push(format!("verify {} {}", phone.id, watch.id));
            if let Some(e) = &self.direct_fail {
                return Err(e.clone());
            }
            let node = format!("{}-node", watch.id);
            self.nodes.insert(watch.id.clone(), node.clone());
            self.connected.push((phone.id.clone(), node.clone()));
            Ok(node)
        }
        fn wear_play_facts(&mut self, phone: &Dev, _: &Dev) -> Result<PlayFacts, String> {
            let serving = self.serving.contains(&phone.id);
            Ok(self
                .play_facts
                .get(&phone.id)
                .cloned()
                .map_or(PlayFacts { companion_installed: true, gms: true, wearable_module: true, serving, debug_boot: Ok(()) }, |f| {
                    PlayFacts { serving: f.serving || serving, ..f }
                }))
        }
        fn wear_play_prepare(&mut self, phone: &Dev) -> Result<sim_android::wear_debug::PlayPrepared, String> {
            if let Some(e) = &self.prepare_fail {
                return Err(e.clone());
            }
            let already = self.serving.contains(&phone.id);
            if !already {
                self.serving.push(phone.id.clone());
                self.wear_calls.push(format!("debug-boot {}", phone.id));
                // The reboots take the phone's adb forwards down, as a real emulator's exit does.
                self.forwards.retain(|(d, ..)| *d != phone.id);
            }
            self.wear_calls.push(format!("play-prepare {}", phone.id));
            Ok(sim_android::wear_debug::PlayPrepared { already, rebooted: !already, ..Default::default() })
        }
        fn wear_direct_remove(&mut self, phone: &Dev) -> Result<DirectRemoved, String> {
            self.wear_calls.push(format!("remove {}", phone.id));
            let was = self.serving.contains(&phone.id);
            self.serving.retain(|p| *p != phone.id);
            Ok(DirectRemoved { row_removed: was, flag_reset: false })
        }
        fn wear_observe(&mut self, phone: &Dev, watch: &Dev, port: u16, direct: bool) -> Result<WearSeen, String> {
            self.observed.push(format!("{} {}", phone.id, watch.id));
            let peers = self
                .connected
                .iter()
                .filter(|(p, _)| *p == phone.id)
                .map(|(_, n)| sim_core::wear::Peer { node: Some(n.clone()), connected: true, enabled: true })
                .collect();
            Ok(WearSeen {
                forward: self.forwards.contains(&(phone.id.clone(), port, COMPANION_PORT)),
                reverse: self.reverses.contains(&(watch.id.clone(), port)),
                companion_installed: (!direct).then_some(true),
                watch_node: self.nodes.get(&watch.id).cloned(),
                status: Some(sim_core::wear::PairingStatus { local: Some("phone-node".into()), peers }),
            })
        }
        fn wear_unbridge(
            &mut self,
            phone: Option<&Dev>,
            watch: Option<&Dev>,
            port: u16,
            companion: &str,
            others: &[u16],
        ) -> Result<Unbridged, String> {
            let name = |d: Option<&Dev>| d.map_or("-", |d| d.id.as_str()).to_owned();
            self.wear_calls.push(format!("unbridge {} {} {port} {companion} {others:?}", name(phone), name(watch)));
            if let Some(p) = phone {
                self.forwards.retain(|(d, h, _)| !(*d == p.id && *h == port && !others.contains(&port)));
            }
            if let Some(w) = watch {
                self.reverses.retain(|(d, _)| *d != w.id);
            }
            Ok(Unbridged::default())
        }
        fn bt_joined(&mut self, dev: &Dev) -> Option<sim_core::netsim::Joined> {
            dev.running.then(|| self.joined.get(&dev.id).cloned()).flatten()
        }
        fn companion_dump(&mut self, phone: &Dev) -> Result<String, String> {
            self.companion.get(&phone.id).cloned().ok_or_else(|| format!("{} has no companion dump", phone.id))
        }
        fn new_id(&mut self) -> Result<String, String> {
            self.next_id += 1;
            Ok(format!("lnk-{:08x}", self.next_id))
        }
        fn now(&mut self) -> String {
            "2026-11-28T12:00:00Z".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, devices: [(&str, &str); 2]) -> Record {
        Record {
            id: id.into(),
            kind: "headset-phone".into(),
            mechanism: link::NET_FORWARD.into(),
            rev: 1,
            members: devices
                .iter()
                .map(|(d, role)| RecordMember { platform: "android".into(), device: (*d).into(), role: (*role).into() })
                .collect(),
            params: Default::default(),
            since: None,
        }
    }

    #[test]
    fn a_file_round_trips_and_keeps_only_good_records_naming_its_device() {
        let good = rec("lnk-00000001", [("pixel", "phone"), ("xr", "headset")]);
        let other = rec("lnk-00000002", [("golden", "phone"), ("xr2", "headset")]);
        let text = file_text(&[good.clone(), other]).expect("text");
        assert!(text.starts_with("{\n  \"links\": [") && text.ends_with("}\n"), "{text}");
        let (links, warnings) = parse_file(&text, (Platform::Android, "PIXEL"), "pixel.avd/simee/links.json");
        assert_eq!(links, std::slice::from_ref(&good), "a record that doesn't name the file's own device (a clone's) is ignored");
        assert!(warnings.is_empty());
        assert_eq!(file_text(&[]), None, "no links: no file");

        let mixed = r#"{"links": [{"id": "lnk-00000001", "kind": "headset-phone", "mechanism": "net-forward", "rev": 1,
            "members": [{"platform": "android", "device": "pixel", "role": "phone"}, {"platform": "android", "device": "xr", "role": "headset"}]},
            {"id": "lnk-00000003", "kind": "pair"}, {"kind": "headset-phone"}]}"#;
        let (links, warnings) = parse_file(mixed, (Platform::Android, "pixel"), "f");
        assert_eq!(links.len(), 1);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("f: link lnk-00000003 skipped"), "{warnings:?}");
        assert!(warnings[1].starts_with("f: link 3 skipped"), "{warnings:?}");
        let (links, warnings) = parse_file("{not json", (Platform::Android, "pixel"), "f");
        assert!(links.is_empty() && warnings[0].contains("not JSON"));
    }

    fn dev(id: &str) -> Dev {
        Dev { platform: Platform::Android, id: id.into(), name: format!("{id} name"), form_factor: None, glasses: false, running: true }
    }

    #[test]
    fn ports_are_named_by_member_id_or_name() {
        let devs = [dev("pixel"), dev("xr")];
        assert_eq!(wanted_ports(&json!({}), &devs), Ok(None));
        assert_eq!(
            wanted_ports(&json!({"ports": {"XR": [8080, 9000, 8080], "pixel name": 5000}}), &devs).map(|w| w.map(|w| w.len())),
            Ok(Some(3))
        );
        let e = wanted_ports(&json!({"ports": {"other": [1]}}), &devs).expect_err("not a member");
        assert_eq!(e, "`ports` names `other`, which isn't one of the link's devices (pixel name, xr name)");
        assert!(wanted_ports(&json!({"ports": {"xr": [0]}}), &devs).expect_err("0").contains("isn't a TCP port"));
        assert!(wanted_ports(&json!({"ports": {"xr": [70000]}}), &devs).expect_err("too big").contains("isn't a TCP port"));
        assert!(wanted_ports(&json!({"ports": [8080]}), &devs).expect_err("a list").contains("maps a device"));
    }

    #[test]
    fn record_ids_are_told_from_pair_uuids() {
        assert!(is_record_id("lnk-0123abcd") && is_record_id("LNK-0123ABCD"));
        assert!(!is_record_id("FA1A0000-0000-4000-8000-000000000001") && !is_record_id("ln"));
    }
}
