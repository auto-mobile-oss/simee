//! Device links on the call's session (docs/design/device-links.md): the iOS pairs and the
//! records' hosts built on `Session`, and the calls that reach the table through it. The methods
//! themselves, the records, Wear OS and the `link` types are `simee-prefs-links`' (#3424).

pub use sim_prefs_links::links::*;

use serde_json::{Value, json};
use sim_core::link::{self, Pair, Record};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{str_param, strings};
use sim_prefs_links::links::records::{Dev, RecordHost};

/// The iOS backend on the call's device set (#409).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Backend<'a>(&'a mut crate::ios::Session);

#[cfg(target_os = "macos")]
impl PairHost for Backend<'_> {
    fn device(&mut self, query: &str) -> Result<Option<Sim>, String> {
        crate::ios::link_device(self.0, query)
    }
    fn pairs(&mut self) -> Result<Vec<Pair>, String> {
        crate::ios::link_pairs(self.0)
    }
    fn can_pair(&mut self, watch: &str, phone: &str) -> Result<(), String> {
        crate::ios::link_can_pair(self.0, watch, phone)
    }
    fn pair(&mut self, watch: &str, phone: &str) -> Result<Pair, String> {
        crate::ios::link_pair(self.0, watch, phone)
    }
    fn activate(&mut self, id: &str) -> Result<(), String> {
        crate::ios::link_activate(self.0, id)
    }
    fn unpair(&mut self, id: &str) -> Result<(), String> {
        crate::ios::link_unpair(self.0, id)
    }
}

/// No simulators, so no pairs, on a host without the simulator service.
#[cfg(not(target_os = "macos"))]
impl PairHost for Backend<'_> {
    fn device(&mut self, _: &str) -> Result<Option<Sim>, String> {
        Ok(None)
    }
    fn pairs(&mut self) -> Result<Vec<Pair>, String> {
        Ok(Vec::new())
    }
    fn can_pair(&mut self, _: &str, _: &str) -> Result<(), String> {
        Err(crate::ios::REASON.into())
    }
    fn pair(&mut self, _: &str, _: &str) -> Result<Pair, String> {
        Err(crate::ios::REASON.into())
    }
    fn activate(&mut self, _: &str) -> Result<(), String> {
        Err(crate::ios::REASON.into())
    }
    fn unpair(&mut self, _: &str) -> Result<(), String> {
        Err(crate::ios::REASON.into())
    }
}

/// Runs a link method: each device the call names is resolved across platforms first, then the
/// method runs on CoreSimulator's pairs, simee's records or both ([`dispatch`]).
pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let mut p = p.clone();
    let mut devices = Vec::new();
    for q in strings(&p, "devices") {
        devices.push(resolve(s, &q, &p)?);
    }
    if !devices.is_empty() {
        p["devices"] = devices.iter().map(|(_, id)| Value::String(id.clone())).collect();
    }
    let device = match str_param(&p, "device").map(str::to_owned) {
        Some(q) => Some(resolve(s, &q, &p)?),
        None => None,
    };
    if let Some((_, id)) = &device {
        p["device"] = Value::String(id.clone());
    }
    dispatch(&mut Hosts(s), method, &p, &devices, device.as_ref())
}

/// The platform and id of the device `query` names.
fn resolve(s: &mut Session, query: &str, p: &Value) -> Result<(Platform, String), String> {
    crate::methods::resolve(s, &json!({"device": query, "platform": p.get("platform")}))
}

/// Both backends on the call's session: CoreSimulator's pairs ([`PairHost`]) and the devices,
/// files and forwards simee's records need ([`RecordHost`]).
struct Hosts<'a>(&'a mut Session);

impl PairHost for Hosts<'_> {
    fn device(&mut self, query: &str) -> Result<Option<Sim>, String> {
        Backend(&mut self.0.ios).device(query)
    }
    fn pairs(&mut self) -> Result<Vec<Pair>, String> {
        Backend(&mut self.0.ios).pairs()
    }
    fn can_pair(&mut self, watch: &str, phone: &str) -> Result<(), String> {
        Backend(&mut self.0.ios).can_pair(watch, phone)
    }
    fn pair(&mut self, watch: &str, phone: &str) -> Result<Pair, String> {
        Backend(&mut self.0.ios).pair(watch, phone)
    }
    fn activate(&mut self, id: &str) -> Result<(), String> {
        Backend(&mut self.0.ios).activate(id)
    }
    fn unpair(&mut self, id: &str) -> Result<(), String> {
        Backend(&mut self.0.ios).unpair(id)
    }
}

/// An AVD as a record sees it.
fn android_dev(d: &sim_android::Device) -> Dev {
    Dev {
        platform: Platform::Android,
        id: d.info.udid.clone(),
        name: d.info.name.clone(),
        form_factor: d.info.form_factor,
        glasses: d.is_glasses(),
        running: d.running.is_some(),
    }
}

impl Hosts<'_> {
    /// simee's state directory of `dev`: `<avd>/simee/` or `<data>/simee/`.
    fn state_dir(&mut self, dev: &Dev) -> Result<std::path::PathBuf, String> {
        match dev.platform {
            Platform::Android => {
                self.0.android.backend().device(&dev.id)?.state_dir().ok_or_else(|| format!("{}'s config can't be read", dev.name))
            }
            #[cfg(target_os = "macos")]
            Platform::Ios => crate::ios::link_state_dir(&mut self.0.ios, &dev.id),
            #[cfg(not(target_os = "macos"))]
            Platform::Ios => Err(crate::ios::REASON.into()),
        }
    }

    /// [`RecordHost::listing`] with the AVDs `avds` (`Android::listed_devices`), each one's file
    /// read from the state directory its description gave, and every simulator.
    fn listing_of(&mut self, avds: Vec<sim_android::Device>) -> Result<Vec<(Dev, Vec<Record>)>, String> {
        let mut out = self.avd_listing(avds);
        out.extend(self.sim_listing()?);
        Ok(out)
    }

    /// The Android side of a listing: files only, the simulator service isn't asked.
    fn avd_listing(&mut self, avds: Vec<sim_android::Device>) -> Vec<(Dev, Vec<Record>)> {
        let mut out = Vec::new();
        for d in avds {
            let dev = android_dev(&d);
            let copy = match d.state_dir() {
                Some(dir) => self.read_file(&dev, &dir),
                None => Err(format!("{}'s config can't be read", dev.name)),
            };
            let copy = copy.unwrap_or_else(|e| records::skipped(&dev, &e));
            out.push((dev, copy));
        }
        out
    }

    /// The iOS side of a listing.
    #[cfg(target_os = "macos")]
    fn sim_listing(&mut self) -> Result<Vec<(Dev, Vec<Record>)>, String> {
        let mut out = Vec::new();
        for sim in crate::ios::link_devices(&mut self.0.ios)? {
            let dev = ios_dev(sim);
            let copy = self.read(&dev).unwrap_or_else(|e| records::skipped(&dev, &e));
            out.push((dev, copy));
        }
        Ok(out)
    }

    #[cfg(not(target_os = "macos"))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn sim_listing(&mut self) -> Result<Vec<(Dev, Vec<Record>)>, String> {
        Ok(Vec::new())
    }

    /// adb bound to the running Android `dev`.
    fn adb(&mut self, dev: &Dev) -> Result<sim_android::apps::Adb, String> {
        if dev.platform == Platform::Ios {
            return Err("iOS simulators share the host's network: nothing is forwarded".into());
        }
        let android = self.0.android.backend();
        android.device(&dev.id)?.adb(android)
    }

    fn read_file(&mut self, dev: &Dev, dir: &std::path::Path) -> Result<Vec<Record>, String> {
        let path = dir.join(records::LINKS_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let (links, warnings) = records::parse_file(&text, (dev.platform, &dev.id), &path.display().to_string());
        for w in warnings {
            sim_core::serve_log::warn("sim_api", &format!("simee: {w}"));
        }
        Ok(links)
    }
}

impl RecordHost for Hosts<'_> {
    fn device(&mut self, platform: Platform, id: &str) -> Result<Option<Dev>, String> {
        match platform {
            Platform::Android => {
                let android = self.0.android.backend();
                if !android.has_avd(id) {
                    return Ok(None);
                }
                Ok(Some(android_dev(&android.device(id)?)))
            }
            #[cfg(target_os = "macos")]
            Platform::Ios => Ok(crate::ios::link_device(&mut self.0.ios, id)?.map(ios_dev)),
            #[cfg(not(target_os = "macos"))]
            Platform::Ios => Ok(None),
        }
    }
    fn all(&mut self) -> Result<Vec<Dev>, String> {
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut out: Vec<Dev> = self.0.android.backend().listed_devices().iter().map(android_dev).collect();
        #[cfg(target_os = "macos")]
        out.extend(crate::ios::link_devices(&mut self.0.ios)?.into_iter().map(ios_dev));
        Ok(out)
    }
    fn listing(&mut self) -> Result<Vec<(Dev, Vec<Record>)>, String> {
        let avds = self.0.android.backend().listed_devices();
        self.listing_of(avds)
    }
    fn read(&mut self, dev: &Dev) -> Result<Vec<Record>, String> {
        let dir = self.state_dir(dev)?;
        self.read_file(dev, &dir)
    }
    fn update(&mut self, dev: &Dev, change: &mut dyn FnMut(&mut Vec<Record>)) -> Result<(), String> {
        let dir = self.state_dir(dev)?;
        let _lock = sim_android::StateLock::take(&dir, records::LINKS_FILE)?;
        let mut links = self.read_file(dev, &dir)?;
        change(&mut links);
        sim_android::write_state_file(&dir, records::LINKS_FILE, records::file_text(&links).as_deref())
    }
    fn hold(&mut self, dev: &Dev) -> Result<Box<dyn std::any::Any>, String> {
        let dir = self.state_dir(dev)?;
        Ok(Box::new(sim_android::StateLock::take(&dir, records::LINK_LOCK)?))
    }
    fn forward(&mut self, dev: &Dev, port: u16) -> Result<u16, String> {
        self.adb(dev)?.forward(port)
    }
    fn forward_at(&mut self, dev: &Dev, host_port: u16, port: u16) -> Result<(), String> {
        self.adb(dev)?.forward_at(host_port, port)
    }
    fn remove_forward(&mut self, dev: &Dev, host_port: u16) -> Result<(), String> {
        self.adb(dev)?.remove_forward(host_port)
    }
    fn forwards(&mut self, dev: &Dev) -> Result<Vec<(u16, u16)>, String> {
        self.adb(dev)?.forwards()
    }
    fn listening(&mut self, dev: &Dev) -> Result<Vec<u16>, String> {
        self.adb(dev)?.listening()
    }
    fn bt_joined(&mut self, dev: &Dev) -> Option<sim_core::netsim::Joined> {
        if dev.platform != Platform::Android || !dev.running {
            return None;
        }
        // emu removes the file at every boot and writes it when it joins, so a running device's
        // file is this boot's.
        let dir = self.state_dir(dev).ok()?;
        sim_core::netsim::parse_joined(&std::fs::read_to_string(dir.join(sim_core::netsim::JOINED_FILE)).ok()?)
    }
    fn companion_dump(&mut self, phone: &Dev) -> Result<String, String> {
        self.adb(phone)?.companion_dump()
    }
    fn wear_facts(&mut self, dev: &Dev) -> Result<wear::WearFacts, String> {
        let adb = self.adb(dev)?;
        let play_store = adb.has_play_store()?;
        Ok(wear::WearFacts { api: adb.api_level()?, play_store, gms: adb.play_services_version()? })
    }
    fn wear_bridge(&mut self, phone: &Dev, watch: &Dev, saved: Option<u16>, taken: &[u16]) -> Result<u16, String> {
        let (phone, watch) = (self.adb(phone)?, self.adb(watch)?);
        sim_android::wear::bridge_with(&phone, &watch, saved, taken)
    }
    fn wear_handshake(&mut self, phone: &Dev, watch: &Dev, wait: std::time::Duration) -> Result<sim_android::wear::Handshake, String> {
        let (phone_adb, watch_adb) = (self.adb(phone)?, self.adb(watch)?);
        sim_android::wear::handshake(&phone_adb, &phone.name, &watch_adb, &watch.name, wait, |_| {})
    }
    fn wear_observe(&mut self, phone: &Dev, watch: &Dev, port: u16, direct: bool) -> Result<wear::WearSeen, String> {
        let (phone, watch) = (self.adb(phone)?, self.adb(watch)?);
        let forward = phone.forwards()?.contains(&(port, sim_core::wear::COMPANION_PORT));
        let reverse = watch.reverse_tunnels()?.iter().any(|t| t.listen == sim_core::wear::COMPANION_PORT && t.target == port);
        let watch_status = watch.pairing_status().ok();
        // An account-free pair has no companion, and its phone says what it is connected to in the
        // Wearable service's dump.
        let (companion_installed, status) = if direct {
            (None, phone.wearable_status().ok())
        } else {
            (watch.companion().and_then(|c| phone.package_version(&c.package)).ok().map(|v| v.installed()), phone.pairing_status().ok())
        };
        Ok(wear::WearSeen { forward, reverse, companion_installed, watch_node: watch_status.and_then(|s| s.local), status })
    }
    fn wear_direct_facts(&mut self, dev: &Dev) -> Result<sim_core::wear_direct::Facts, String> {
        self.adb(dev)?.direct_facts()
    }
    fn wear_direct_prepare(&mut self, phone: &Dev) -> Result<sim_android::wear_direct::Prepared, String> {
        sim_android::wear_direct::prepare(&self.adb(phone)?, sim_android::wear_direct::Pace::default())
    }
    fn wear_direct_verify(&mut self, phone: &Dev, watch: &Dev) -> Result<String, String> {
        let (phone_adb, watch_adb) = (self.adb(phone)?, self.adb(watch)?);
        let node = watch_adb.pairing_status()?.local.ok_or_else(|| {
            format!(
                "the watch {} has no Data Layer node yet: Google Play services isn't ready (wait for the device to finish booting)",
                watch.name
            )
        })?;
        sim_android::wear_direct::verify(
            &phone_adb,
            &phone.name,
            &watch_adb,
            &watch.name,
            &node,
            sim_android::wear_direct::Pace::default(),
        )?;
        Ok(node)
    }
    fn wear_direct_remove(&mut self, phone: &Dev) -> Result<sim_android::wear_direct::Removed, String> {
        sim_android::wear_direct::remove(&self.adb(phone)?, false)
    }
    fn wear_play_facts(&mut self, phone: &Dev, watch: &Dev) -> Result<sim_core::wear_direct::PlayFacts, String> {
        let (phone_adb, watch_adb) = (self.adb(phone)?, self.adb(watch)?);
        let companion = watch_adb.companion()?.package;
        let android = self.0.android.backend();
        let sysdir = android.device(&phone.id)?.avd.map(|a| a.sysdir);
        let pace = sim_android::wear_direct::Pace { wait: std::time::Duration::from_secs(5), ..Default::default() };
        sim_android::wear_debug::play_facts(&phone_adb, &companion, sysdir.as_deref(), pace)
    }
    fn wear_play_prepare(&mut self, phone: &Dev) -> Result<sim_android::wear_debug::PlayPrepared, String> {
        let android = self.0.android.backend();
        let device = android.device(&phone.id)?;
        let avd = device.avd.as_ref().ok_or_else(|| format!("{}: its AVD can't be read", phone.name))?;
        let sqlite = sim_android::wear_debug::sqlite_for(&avd.sysdir, &emu_avd::state_dir(&avd.dir))?;
        let mut reboots = sim_android::wear_debug::AvdReboots::new(android, &device)?;
        let pace = sim_android::wear_direct::Pace { wait: std::time::Duration::from_secs(120), ..Default::default() };
        sim_android::wear_debug::prepare_play(&device.adb(android)?, &sqlite, &mut reboots, pace)
    }
    fn wear_unbridge(
        &mut self,
        phone: Option<&Dev>,
        watch: Option<&Dev>,
        port: u16,
        companion: &str,
        others: &[u16],
    ) -> Result<sim_android::wear::Unbridged, String> {
        let phone = phone.map(|d| self.adb(d)).transpose()?;
        let watch = watch.map(|d| self.adb(d)).transpose()?;
        sim_android::wear::unbridge(phone.as_ref(), watch.as_ref(), port, companion, others)
    }
    fn new_id(&mut self) -> Result<String, String> {
        sim_core::entropy::hex(4).map(|h| format!("lnk-{h}")).map_err(|e| e.to_string())
    }
    fn now(&mut self) -> String {
        crate::prefs::Date::from_unix(crate::prefs::Date::now().unix_secs(), 0).to_iso8601()
    }
}

/// What a boot, a start or a server's start owes the saved Wear OS pairs (`wear::reconcile_all`):
/// rebuilds a gone bridge and takes down what a removed pair left on a device that was shut down;
/// and the saved headset links' forwards (`records::reconcile_forwards`), made again on their saved
/// ports when gone.
/// Best effort: what it did or failed at goes to stderr, never to the caller.
pub(crate) fn reconcile(s: &mut Session) {
    static STALE: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut stale = STALE.lock().unwrap_or_else(|e| e.into_inner());
    for line in wear::reconcile_all(&mut Hosts(s)).into_iter().chain(records::reconcile_forwards(&mut Hosts(s), &mut stale)) {
        sim_core::serve_log::warn("sim_api", &format!("simee: {line}"));
    }
}

/// [`device_links`] on the call's session. A failure lists no links and says why on stderr: a
/// device listing never fails over its links.
/// `android` is the AVDs the caller listed already (`Android::listed_devices`), so they aren't
/// listed again; `None` lists them.
pub(crate) fn device_links_of(s: &mut Session, android: Option<Vec<sim_android::Device>>) -> link::DeviceLinks {
    let mut h = Hosts(s);
    let links = match android {
        Some(avds) => h.listing_of(avds).and_then(|listing| device_links_in(&mut h, listing)),
        None => device_links(&mut h),
    };
    links.unwrap_or_else(|e| {
        sim_core::serve_log::warn("sim_api", &format!("simee: devices' links skipped: {e}"));
        link::DeviceLinks::new()
    })
}

/// The links of the Android devices `avds`, for a listing without iOS rows (#5902). The simulator
/// service is asked only when one of their records names an iOS member, whose state the link's
/// depends on; with `ask_ios` false (it didn't answer already) that is `None`.
pub(crate) fn android_links_of(s: &mut Session, avds: Vec<sim_android::Device>, ask_ios: bool) -> Option<link::DeviceLinks> {
    let mut h = Hosts(s);
    let mut listing = h.avd_listing(avds);
    let mixed = listing.iter().flat_map(|(_, copy)| copy).flat_map(|r| &r.members).any(|m| m.platform == Platform::Ios.as_str());
    let links = if !mixed {
        records::views(&mut h, listing).map(|views| link::by_device(&views))
    } else if ask_ios {
        h.sim_listing().and_then(|sims| {
            listing.extend(sims);
            device_links_in(&mut h, listing)
        })
    } else {
        return None;
    };
    Some(links.unwrap_or_else(|e| {
        sim_core::serve_log::warn("sim_api", &format!("simee: devices' links skipped: {e}"));
        link::DeviceLinks::new()
    }))
}

/// The links a call on devices of `platform` alone needs (`info`'s device, `boot_many`'s): for
/// Android, [`android_links_of`], so the call doesn't open the simulator service (about 100 ms the
/// first time in a process) for watch pairs that can't be among them. `None` reads every device's.
pub(crate) fn links_beside(s: &mut Session, platform: Option<Platform>) -> link::DeviceLinks {
    if platform == Some(Platform::Android) {
        let avds = s.android.backend().listed_devices();
        return android_links_of(s, avds, true).unwrap_or_default();
    }
    device_links_of(s, None)
}

/// `p` with `link_hints`: the links of the device `p` names as an export records them
/// (docs/design/device-links.md, "Snapshots, export and import"), each peer as it is now (its
/// name, form factor and system image or runtime). Whatever the caller passed as `link_hints` is
/// replaced: an export records only the device's own links.
pub(crate) fn with_hints(s: &mut Session, p: &Value) -> Value {
    let mut p = p.clone();
    let hints = match crate::methods::resolve(s, &p) {
        Ok(device) => hints(s, &device),
        Err(_) => Vec::new(),
    };
    p["link_hints"] = json!(hints);
    p
}

fn hints(s: &mut Session, device: &(Platform, String)) -> Vec<sim_bundle::LinkHint> {
    let links = device_links_of(s, None);
    let Some(own) = links.get(&link::device_key(device.0, &device.1)) else { return Vec::new() };
    own.iter()
        .map(|l| sim_bundle::LinkHint {
            kind: l.kind.clone(),
            role: l.role.clone(),
            mechanism: Some(l.mechanism.clone()).filter(|m| !m.is_empty()),
            peers: l.peers.iter().map(|m| peer_hint(s, m)).collect(),
        })
        .collect()
}

/// A peer as a hint says what it was: its name, form factor and system image or runtime, or only
/// its id when it can't be read.
fn peer_hint(s: &mut Session, m: &link::RecordMember) -> sim_bundle::PeerHint {
    let info: Option<sim_core::device::DeviceInfo> = match Platform::parse(&m.platform) {
        Some(Platform::Android) => s.android.backend().device(&m.device).ok().filter(|d| d.avd.is_some()).map(|d| d.info),
        Some(Platform::Ios) => crate::ios::call(&mut s.ios, "info", &json!({"device": m.device}))
            .ok()
            .and_then(|v| serde_json::from_value(v["device"].clone()).ok()),
        None => None,
    };
    sim_bundle::PeerHint {
        platform: m.platform.clone(),
        name: info.as_ref().map_or_else(|| m.device.clone(), |i| i.name.clone()),
        role: m.role.clone(),
        form_factor: info.as_ref().and_then(|i| i.form_factor).map(|f| f.as_str().to_owned()),
        runtime: info.map(|i| i.runtime_id).filter(|r| !r.is_empty()),
    }
}

/// [`companions`] of `main` on the call's session.
pub(crate) fn companions_of(s: &mut Session, main: &(Platform, String)) -> Result<(Vec<Companion>, Vec<Companion>), String> {
    companions(&mut Hosts(s), main)
}

/// `delete` on the call's session, every link of the device removed first ([`delete_unlinking`]).
/// A device that doesn't resolve goes straight to `delete`, which says why.
pub(crate) fn delete(s: &mut Session, p: &Value, delete: impl FnOnce(&mut Session) -> Result<Value, String>) -> Result<Value, String> {
    let Ok(device) = crate::methods::resolve(s, p) else { return delete(s) };
    delete_unlinking(&mut Hosts(s), &device, |h| delete(h.0))
}

/// `create {companion}`'s companion, resolved before anything is created.
pub(crate) fn companion(s: &mut Session, query: &str, p: &Value) -> Result<(Platform, String), String> {
    resolve(s, query, p).map_err(|e| format!("companion `{query}`: {e}; nothing was created"))
}

/// `create {companion}`'s link of the new device `made` and `companion`, on the call's session.
pub(crate) fn link_new(s: &mut Session, made: &(Platform, String), companion: &(Platform, String), p: &Value) -> Result<Value, String> {
    link_pair(&mut Hosts(s), made, companion, p)
}

/// The hints [`with_hints`] puts in `p`, as the export's options take them.
pub(crate) fn hints_in(p: &Value) -> Vec<sim_bundle::LinkHint> {
    p.get("link_hints").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_docs_and_schemas_agree_with_the_method_table() {
        for (method, params, _) in crate::METHODS.iter().filter(|(m, ..)| is_method(m)) {
            assert!(params.contains("set?"), "{method} takes the device set (#409)");
            assert!(crate::output_schema(method).is_some(), "{method} has no output schema");
            let schema = crate::input_schema(method).expect("input schema");
            for (name, prop) in schema["properties"].as_object().expect("properties") {
                assert!(prop.get("type").is_some(), "{method}'s `{name}` has no type in schema.rs");
            }
        }
        let schema = crate::input_schema("links").expect("links");
        assert_eq!(schema["properties"]["state"]["type"], "string", "a link state's name, not a number");
        assert_eq!(crate::input_schema("link").expect("link")["properties"]["active"]["type"], "boolean");
    }

    #[test]
    fn the_methods_are_lifecycle_tools_with_their_effects() {
        use crate::catalog::{Effect, Group, effect, group};
        for m in METHODS {
            assert_eq!(group(m), Some(Group::Lifecycle), "{m}");
            assert_eq!(crate::platforms(m), Platform::ALL, "{m}: watch pairs on iOS, headset-phone links on both");
        }
        assert_eq!(effect("links"), Some(Effect::Read));
        assert_eq!(effect("link_status"), Some(Effect::Read));
        assert_eq!(effect("link"), Some(Effect::Set));
        // CoreSimulator's unpair may shut the watch down and erase it (docs/design/device-links.md,
        // open question 12): classed as what it may do until a device shows it doesn't.
        assert_eq!(effect("unlink"), Some(Effect::Destroy));
        // Not in `core` yet: the design puts `links` and `link_status` there, but their schemas
        // grow the default tools/list past the MCP evals' 10% budget (+21.7%).
        assert!(METHODS.iter().all(|m| !crate::catalog::CORE.contains(m)));
    }
}
