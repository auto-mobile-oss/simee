//! Device links (docs/design/device-links.md): `link`, `unlink`, `links` and `link_status`.
//!
//! iOS `watch-phone` links are CoreSimulator's own device pairs (#423), made, made active and
//! removed in-process through `sim-coresim` (`simctl pair`, `pair_activate`, `unpair` and `list
//! pairs` are the public front of the same calls). CoreSimulator's record (the device set's
//! `device_set.plist`) is the truth: a link's id is the pair's UUID, and every read re-derives the
//! state from it and from whether each member runs, so a server restart loses nothing.
//!
//! `headset-phone` links, on both platforms, are records simee keeps in each member's
//! `links.json` (`records.rs`, #535). Wear OS `watch-phone` links between Android devices (`wear.rs`, #445) are records too. Android
//! Automotive (#439) comes later and is refused with the reason. `network` links, on either platform or both, are
//! records too (#427): forwards to the Android members' ports, or none between simulators alone.

pub(crate) mod records;
pub(crate) mod wear;

use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_core::link::{self, LinkKind, LinkState, Member, Pair, Record, Role};
use sim_core::platform::Platform;

use self::records::{Dev, RecordHost};
use crate::methods::Session;
use crate::params::{opt_bool, str_param, strings};

pub const METHODS: &[&str] = &["link", "unlink", "links", "link_status"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// A simulator as a link sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sim {
    pub udid: String,
    pub name: String,
    pub form_factor: Option<FormFactor>,
    /// Booted.
    pub running: bool,
}

/// CoreSimulator's devices and device pairs in the call's device set: the iOS backend, or a fake.
pub(crate) trait PairHost {
    /// The simulator `query` (a UDID or a name) names; `None` when there is none.
    fn device(&mut self, query: &str) -> Result<Option<Sim>, String>;
    /// Every pair in the set.
    fn pairs(&mut self) -> Result<Vec<Pair>, String>;
    /// Whether CoreSimulator would pair them, without pairing: its refusal as the error.
    fn can_pair(&mut self, watch: &str, phone: &str) -> Result<(), String>;
    /// Pairs them: the new pair.
    fn pair(&mut self, watch: &str, phone: &str) -> Result<Pair, String>;
    /// Makes the pair its phone's active one.
    fn activate(&mut self, id: &str) -> Result<(), String>;
    /// Removes the pair.
    fn unpair(&mut self, id: &str) -> Result<(), String>;
}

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

/// A simulator as a record sees it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn ios_dev(s: Sim) -> Dev {
    Dev { platform: Platform::Ios, id: s.udid, name: s.name, form_factor: s.form_factor, glasses: false, running: s.running }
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
        #[cfg(target_os = "macos")]
        for sim in crate::ios::link_devices(&mut self.0.ios)? {
            let dev = ios_dev(sim);
            let copy = self.read(&dev).unwrap_or_else(|e| records::skipped(&dev, &e));
            out.push((dev, copy));
        }
        Ok(out)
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
            eprintln!("simee: {w}");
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
        eprintln!("simee: {line}");
    }
}

/// A link method past device resolution (`devices` and `device` as (platform, id)): a watch pair
/// goes to CoreSimulator ([`run`]), a kept link (`lnk-…`, `headset-phone`) to its records, and a
/// listing, an unlink or a status by device to both.
pub(crate) fn dispatch<H: PairHost + RecordHost>(
    h: &mut H,
    method: &str,
    p: &Value,
    devices: &[(Platform, String)],
    device: Option<&(Platform, String)>,
) -> Result<Value, String> {
    match method {
        "link" => link_any(h, p, devices),
        "unlink" => unlink_any(h, p, device),
        "links" => links_any(h, p, device),
        "link_status" => status_any(h, p, device),
        other => Err(format!("unknown link method `{other}`")),
    }
}

/// Every device's links (`link::by_device`): CoreSimulator's pairs and the links simee keeps, each
/// state from the members alone ([`records::views`]), so no guest is asked: what `devices`, `info`
/// and `devices_usage` list per device.
pub(crate) fn device_links<H: PairHost + RecordHost>(h: &mut H) -> Result<link::DeviceLinks, String> {
    let listing = h.listing()?;
    device_links_in(h, listing)
}

/// [`device_links`] over a listing made already ([`RecordHost::listing`]'s answer).
fn device_links_in<H: PairHost + RecordHost>(h: &mut H, listing: Vec<(Dev, Vec<Record>)>) -> Result<link::DeviceLinks, String> {
    let mut views = Vec::new();
    for pair in PairHost::pairs(h)? {
        let state = pair_state(h, &pair)?.0;
        let member = |device: &str, role: Role| link::RecordMember {
            platform: Platform::Ios.as_str().into(),
            device: device.into(),
            role: role.as_str().into(),
        };
        let members = vec![member(&pair.phone, Role::Phone), member(&pair.watch, Role::Watch)];
        views.push(link::LinkView {
            id: pair.id,
            kind: LinkKind::WatchPhone.as_str().into(),
            mechanism: link::CORESIM_PAIR.into(),
            state,
            members,
        });
    }
    views.extend(records::views(h, listing)?);
    Ok(link::by_device(&views))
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
        eprintln!("simee: devices' links skipped: {e}");
        link::DeviceLinks::new()
    })
}

/// The links of the device `platform` and `id` name (as a device object or a usage row has them):
/// none when it is in no link, `None` when it doesn't say its platform and id.
pub(crate) fn links_of<'a>(by: &'a link::DeviceLinks, platform: &Value, id: &Value) -> Option<&'a [link::DeviceLink]> {
    let key = link::device_key(Platform::parse(platform.as_str()?)?, id.as_str()?);
    Some(by.get(&key).map_or(&[], Vec::as_slice))
}

/// `links` on a device object (`udid`, `platform`): its entries in `by`.
pub(crate) fn put_links(by: &link::DeviceLinks, device: &mut Value) {
    if let Some(links) = links_of(by, &device["platform"], &device["udid"]) {
        device["links"] = json!(links);
    }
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

/// The hints [`with_hints`] puts in `p`, as the export's options take them.
pub(crate) fn hints_in(p: &Value) -> Vec<sim_bundle::LinkHint> {
    p.get("link_hints").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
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

/// A device linked to the one a `boot {companions}` boots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Companion {
    pub platform: Platform,
    pub id: String,
    pub name: String,
    pub role: String,
}

/// The devices linked to `main`, split by dependency order: the phones it depends on boot
/// `before` it, everything else (a phone's watches and headsets) `after`. Each device is listed
/// once, in the order its links are kept. Reads kept links and CoreSimulator's pairs.
pub(crate) fn companions<H: PairHost + RecordHost>(
    h: &mut H,
    main: &(Platform, String),
) -> Result<(Vec<Companion>, Vec<Companion>), String> {
    // An iOS name stays a name where `resolve` has no AVD to tell it from (a host with none): the
    // pairs and records speak UDIDs.
    let named = main;
    let udid = if named.0 == Platform::Ios { PairHost::device(h, &named.1)?.map(|sim| sim.udid) } else { None };
    let main = &(named.0, udid.unwrap_or_else(|| named.1.clone()));
    // (platform, id, role) of every peer, and `main`'s own role in the link it shares with it.
    let mut peers: Vec<(Platform, String, String, bool)> = Vec::new();
    if let Some(dev) = RecordHost::device(h, main.0, &main.1)? {
        for r in records::of_device(h, &dev)? {
            let own_phone = r.members.iter().any(|m| {
                m.role == Role::Phone.as_str() && Platform::parse(&m.platform) == Some(main.0) && m.device.eq_ignore_ascii_case(&main.1)
            });
            for m in r.members.iter().filter(|m| !(Platform::parse(&m.platform) == Some(main.0) && m.device.eq_ignore_ascii_case(&main.1)))
            {
                if let Some(p) = Platform::parse(&m.platform) {
                    peers.push((p, m.device.clone(), m.role.clone(), own_phone));
                }
            }
        }
    }
    if main.0 == Platform::Ios {
        for pair in PairHost::pairs(h)?.into_iter().filter(|q| q.has(&main.1)) {
            let own_phone = pair.phone.eq_ignore_ascii_case(&main.1);
            let (peer, role) = if own_phone { (pair.watch, Role::Watch) } else { (pair.phone, Role::Phone) };
            peers.push((Platform::Ios, peer, role.as_str().to_owned(), own_phone));
        }
    }
    let (mut before, mut after) = (Vec::<Companion>::new(), Vec::<Companion>::new());
    for (platform, id, role, own_phone) in peers {
        if before.iter().chain(after.iter()).any(|c| c.platform == platform && c.id.eq_ignore_ascii_case(&id)) {
            continue;
        }
        let name = RecordHost::device(h, platform, &id)?.map_or_else(|| id.clone(), |d| d.name);
        let first = role == Role::Phone.as_str() && !own_phone;
        (if first { &mut before } else { &mut after }).push(Companion { platform, id, name, role });
    }
    Ok((before, after))
}

/// [`companions`] of `main` on the call's session.
pub(crate) fn companions_of(s: &mut Session, main: &(Platform, String)) -> Result<(Vec<Companion>, Vec<Companion>), String> {
    companions(&mut Hosts(s), main)
}

/// `boot` with its companions, in dependency order: `before` first, then `main`, then `after`
/// (not at all when `main` failed: they depend on it). A companion that fails is reported in the
/// result's `companions` and never fails the boot; each one's `admission` is reported with it.
pub(crate) fn boot_around(
    before: &[Companion],
    after: &[Companion],
    mut boot: impl FnMut(&Companion) -> Result<Value, String>,
    main: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    let mut report = Vec::new();
    let mut one = |c: &Companion, boot: &mut dyn FnMut(&Companion) -> Result<Value, String>| {
        let mut r = json!({"device": c.id, "name": c.name, "platform": c.platform.as_str(), "role": c.role});
        match boot(c) {
            Ok(done) => {
                r["booted"] = json!(true);
                if let Some(a) = done.get("admission") {
                    r["admission"] = a.clone();
                }
            }
            Err(e) => {
                r["booted"] = json!(false);
                r["error"] = json!(e);
            }
        }
        report.push(r);
    };
    for c in before {
        one(c, &mut boot);
    }
    let mut result = main()?;
    for c in after {
        one(c, &mut boot);
    }
    if result.is_null() {
        result = json!({});
    }
    if let Some(o) = result.as_object_mut() {
        o.insert("companions".into(), Value::Array(report));
    }
    Ok(result)
}

/// `delete` on the call's session, every link of the device removed first ([`delete_unlinking`]).
/// A device that doesn't resolve goes straight to `delete`, which says why.
pub(crate) fn delete(s: &mut Session, p: &Value, delete: impl FnOnce(&mut Session) -> Result<Value, String>) -> Result<Value, String> {
    let Ok(device) = crate::methods::resolve(s, p) else { return delete(s) };
    delete_unlinking(&mut Hosts(s), &device, |h| delete(h.0))
}

/// `delete` of `device` (owner decision 4, docs/design/device-links.md "Lifecycle"): every link
/// it is in goes first, CoreSimulator's pairs and simee's records with each peer's copy, so no
/// broken link is left behind; then `delete` runs. A device that runs, or that can't be read, goes
/// straight to `delete` with its links as they are (a running device is refused there, and a
/// broken AVD must stay deletable). An unlink that fails refuses the delete. When links were
/// removed the result carries `unlinked` (their ids) and `teardown`, as `unlink` returns them.
pub(crate) fn delete_unlinking<H: PairHost + RecordHost>(
    h: &mut H,
    device: &(Platform, String),
    delete: impl FnOnce(&mut H) -> Result<Value, String>,
) -> Result<Value, String> {
    let dev = match RecordHost::device(h, device.0, &device.1) {
        Ok(Some(dev)) if !dev.running => dev,
        _ => return delete(h),
    };
    let out = unlink_any(h, &json!({"device": dev.id}), Some(&(dev.platform, dev.id.clone())))
        .map_err(|e| format!("{} wasn't deleted: removing its links failed: {e}", dev.name))?;
    let unlinked: Vec<String> = out["unlinked"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    if let Some(e) = out["error"].as_str() {
        let done = if unlinked.is_empty() { String::new() } else { format!("; it was unlinked from {} first", unlinked.join(", ")) };
        return Err(format!("{} wasn't deleted: removing its links failed: {e}{done}", dev.name));
    }
    let mut result = delete(h)
        .map_err(|e| if unlinked.is_empty() { e } else { format!("{e} (its links {} were removed first)", unlinked.join(", ")) })?;
    if !unlinked.is_empty() {
        if result.is_null() {
            result = json!({});
        }
        if let Some(o) = result.as_object_mut() {
            o.insert("unlinked".into(), out["unlinked"].clone());
            o.insert("teardown".into(), out["teardown"].clone());
        }
    }
    Ok(result)
}

/// `create {companion}`'s companion, resolved before anything is created.
pub(crate) fn companion(s: &mut Session, query: &str, p: &Value) -> Result<(Platform, String), String> {
    resolve(s, query, p).map_err(|e| format!("companion `{query}`: {e}; nothing was created"))
}

/// `create {companion}`'s link of the new device `made` and `companion`, on the call's session.
pub(crate) fn link_new(s: &mut Session, made: &(Platform, String), companion: &(Platform, String), p: &Value) -> Result<Value, String> {
    link_pair(&mut Hosts(s), made, companion, p)
}

/// `link {devices: [made, companion], kind?}`, the devices already resolved: the link object.
fn link_pair<H: PairHost + RecordHost>(
    h: &mut H,
    made: &(Platform, String),
    companion: &(Platform, String),
    p: &Value,
) -> Result<Value, String> {
    let devices = [made.clone(), companion.clone()];
    let mut q = json!({"devices": [made.1, companion.1]});
    if let Some(kind) = p.get("kind").filter(|k| !k.is_null()) {
        q["kind"] = kind.clone();
    }
    dispatch(h, "link", &q, &devices, None).map(|r| r["link"].clone())
}

/// The record device `(platform, id)`, or the error naming it.
fn need_dev(h: &mut dyn RecordHost, (platform, id): &(Platform, String)) -> Result<Dev, String> {
    h.device(*platform, id)?.ok_or_else(|| format!("no device matches `{id}`"))
}

fn link_any<H: PairHost + RecordHost>(h: &mut H, p: &Value, devices: &[(Platform, String)]) -> Result<Value, String> {
    if let Some(id) = str_param(p, "link") {
        if !records::is_record_id(id) {
            return run(h, "link", p);
        }
        let r = records::find(h, id)?;
        let devs = records::existing_members(h, &r)?;
        return link_devs(h, Some(LinkKind::parse(&r.kind)?), &devs, p);
    }
    let mut devs = Vec::new();
    for d in devices {
        devs.push(need_dev(h, d)?);
    }
    link_devs(h, records::opt_kind(p)?, &devs, p)
}

/// The member rules on `devs`, then the adapter their kind and platform take.
fn link_devs<H: PairHost + RecordHost>(h: &mut H, kind: Option<LinkKind>, devs: &[Dev], p: &Value) -> Result<Value, String> {
    let candidates: Vec<link::Candidate<'_>> =
        devs.iter().map(|d| link::Candidate { id: &d.id, name: &d.name, platform: d.platform, form_factor: d.form_factor }).collect();
    let (kind, roles) = link::plan(kind, &candidates)?;
    match (kind, devs[0].platform) {
        (LinkKind::HeadsetPhone | LinkKind::Network, _) => records::link(h, kind, devs, &roles, p),
        (LinkKind::WatchPhone, Platform::Android) => wear::link(h, devs, &roles, p),
        // CoreSimulator's pairs, and the refusals of the kinds iOS doesn't have yet.
        (_, Platform::Ios) => run(h, "link", p),
        (kind, Platform::Android) => Err(format!(
            "{} links between Android devices aren't implemented yet: only headset-phone (an Android XR headset and a phone, \
             net-forward), watch-phone (Wear OS) and network are; Android Automotive is #439",
            kind.as_str()
        )),
    }
}

fn unlink_any<H: PairHost + RecordHost>(h: &mut H, p: &Value, device: Option<&(Platform, String)>) -> Result<Value, String> {
    let kind = records::opt_kind(p)?;
    match (str_param(p, "link"), device) {
        (Some(id), _) if records::is_record_id(id) => {
            let r = records::find(h, id)?;
            let (unlinked, teardown) = records::unlink(h, &[r]).map_err(|p| p.error)?;
            Ok(json!({"unlinked": unlinked, "teardown": teardown}))
        }
        (None, Some(d)) => {
            let mut out = if d.0 == Platform::Ios { run(h, "unlink", p)? } else { json!({"unlinked": [], "teardown": []}) };
            let Some(dev) = RecordHost::device(h, d.0, &d.1)? else {
                return if d.0 == Platform::Ios { Ok(out) } else { Err(format!("no device matches `{}`", d.1)) };
            };
            let targets: Vec<Record> =
                records::of_device(h, &dev)?.into_iter().filter(|r| kind.is_none_or(|k| r.kind == k.as_str())).collect();
            let (unlinked, teardown) = records::unlink(h, &targets).unwrap_or_else(|p| {
                out["error"] = json!(p.error);
                (p.unlinked, p.teardown)
            });
            for (key, more) in [("unlinked", unlinked), ("teardown", teardown)] {
                if let Some(list) = out[key].as_array_mut() {
                    list.extend(more);
                }
            }
            Ok(out)
        }
        _ => run(h, "unlink", p),
    }
}

fn links_any<H: PairHost + RecordHost>(h: &mut H, p: &Value, device: Option<&(Platform, String)>) -> Result<Value, String> {
    let kind = records::opt_kind(p)?;
    let state = str_param(p, "state").map(LinkState::parse).transpose()?;
    let mut out = match device {
        Some((Platform::Android, _)) => Vec::new(),
        _ => run(h, "links", p)?.as_array().cloned().unwrap_or_default(),
    };
    let dev = match device {
        Some(d) => Some(need_dev(h, d)?),
        None => None,
    };
    out.extend(records::links(h, dev.as_ref(), kind, state)?);
    Ok(Value::Array(out))
}

fn status_any<H: PairHost + RecordHost>(h: &mut H, p: &Value, device: Option<&(Platform, String)>) -> Result<Value, String> {
    let d = match (str_param(p, "link"), device) {
        (Some(id), _) if records::is_record_id(id) => {
            let r = records::find(h, id)?;
            return records::status(h, &r);
        }
        (None, Some(d)) => d,
        _ => return run(h, "link_status", p),
    };
    let dev = RecordHost::device(h, d.0, &d.1)?;
    let recs = match &dev {
        Some(dev) => records::of_device(h, dev)?,
        None => Vec::new(),
    };
    let pairs: Vec<Pair> =
        if d.0 == Platform::Ios { PairHost::pairs(h)?.into_iter().filter(|q| q.has(&d.1)).collect() } else { Vec::new() };
    match (recs.as_slice(), pairs.len()) {
        ([r], 0) => records::status(h, r),
        ([], 1) => run(h, "link_status", p),
        ([], 0) => match dev {
            Some(dev) => Err(format!("{} is in no link", dev.name)),
            None => run(h, "link_status", p),
        },
        _ => {
            let ids: Vec<&str> = recs.iter().map(|r| r.id.as_str()).chain(pairs.iter().map(|q| q.id.as_str())).collect();
            let name = dev.as_ref().map_or(d.1.as_str(), |dev| dev.name.as_str());
            Err(format!("{name} is in {} links ({}); name one with `link`", ids.len(), ids.join(", ")))
        }
    }
}

/// A link method on `host`, past device resolution.
pub(crate) fn run(host: &mut dyn PairHost, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "link" => link(host, p),
        "unlink" => unlink(host, p),
        "links" => links(host, p),
        "link_status" => link_status(host, p),
        other => Err(format!("unknown link method `{other}`")),
    }
}

/// The simulator `query` names, or the error naming it.
fn need_device(host: &mut dyn PairHost, query: &str) -> Result<Sim, String> {
    host.device(query)?.ok_or_else(|| format!("no device matches `{query}`"))
}

fn opt_kind(p: &Value) -> Result<Option<LinkKind>, String> {
    str_param(p, "kind").map(LinkKind::parse).transpose()
}

/// The pair whose id is `id` (in any case), or the error naming it.
fn find_pair(host: &mut dyn PairHost, id: &str) -> Result<Pair, String> {
    host.pairs()?.into_iter().find(|p| p.id.eq_ignore_ascii_case(id)).ok_or_else(|| format!("no link `{id}` (`links` lists them)"))
}

/// A pair's state and why, derived from its members, and the phone and the watch (`None` when gone).
fn pair_state(host: &mut dyn PairHost, pair: &Pair) -> Result<(LinkState, String, Option<Sim>, Option<Sim>), String> {
    let phone = host.device(&pair.phone)?;
    let watch = host.device(&pair.watch)?;
    fn member<'a>(udid: &'a str, sim: &'a Option<Sim>) -> Member<'a> {
        match sim {
            Some(s) if s.running => Member::Running(&s.name),
            Some(s) => Member::Stopped(&s.name),
            None => Member::Missing(udid),
        }
    }
    let (state, reason) = link::pair_state(pair.connected, member(&pair.watch, &watch), member(&pair.phone, &phone));
    Ok((state, reason, phone, watch))
}

/// A pair as the link object every method returns: its members (phone first), the state derived
/// from them, and whether it is its phone's active pair.
fn link_json(host: &mut dyn PairHost, pair: &Pair) -> Result<Value, String> {
    let (state, reason, phone, watch) = pair_state(host, pair)?;
    let json_member = |udid: &str, sim: &Option<Sim>, role: Role| {
        json!({
            "device": udid,
            "name": sim.as_ref().map(|s| s.name.as_str()),
            "platform": Platform::Ios.as_str(),
            "role": role.as_str(),
            "running": sim.as_ref().is_some_and(|s| s.running),
        })
    };
    Ok(json!({
        "id": pair.id,
        "kind": LinkKind::WatchPhone.as_str(),
        "mechanism": link::CORESIM_PAIR,
        "state": state.as_str(),
        "reason": reason,
        // CoreSimulator keeps no time for a pair, and simee keeps no copy of it yet.
        "since": null,
        "active": pair.active,
        "members": [json_member(&pair.phone, &phone, Role::Phone), json_member(&pair.watch, &watch, Role::Watch)],
    }))
}

/// `link`: pairs a watch with a phone, or returns the pair they already make; `link` (an id)
/// names a pair that exists instead. `active: true` makes it its phone's active one
/// (`pair_activate`). A pair this call made whose activation fails is unpaired again, so the
/// failed call leaves the set as it found it.
fn link(host: &mut dyn PairHost, p: &Value) -> Result<Value, String> {
    let activate = opt_bool(p, "active")? == Some(true);
    let (pair, made) = match str_param(p, "link") {
        Some(id) => {
            let pair = find_pair(host, id)?;
            for udid in [&pair.watch, &pair.phone] {
                if host.device(udid)?.is_none() {
                    return Err(format!("link {} is broken: {udid} no longer exists; `unlink` it", pair.id));
                }
            }
            (pair, false)
        }
        None => pair_devices(host, p)?,
    };
    if activate
        && !pair.active
        && let Err(e) = host.activate(&pair.id)
    {
        if !made {
            return Err(e);
        }
        return Err(match host.unpair(&pair.id) {
            Ok(()) => format!("activating the new link failed, so it was unpaired again (nothing was linked): {e}"),
            Err(u) => format!("activating the new link {} failed ({e}), and unpairing it again failed too ({u}): `unlink` it", pair.id),
        });
    }
    // Activating one pair makes the phone's others inactive: read it as CoreSimulator has it now.
    let pair = host.pairs()?.into_iter().find(|q| q.id == pair.id).unwrap_or(pair);
    Ok(json!({"link": link_json(host, &pair)?}))
}

/// The pair `devices` make, and whether this call made it: the one CoreSimulator already has, or a
/// new one, after the member rules and CoreSimulator's own check.
fn pair_devices(host: &mut dyn PairHost, p: &Value) -> Result<(Pair, bool), String> {
    let kind = opt_kind(p)?;
    let mut sims = Vec::new();
    for q in strings(p, "devices") {
        sims.push(need_device(host, &q)?);
    }
    let candidates: Vec<link::Candidate<'_>> =
        sims.iter().map(|s| link::Candidate { id: &s.udid, name: &s.name, platform: Platform::Ios, form_factor: s.form_factor }).collect();
    let (kind, roles) = link::plan(kind, &candidates)?;
    if kind != LinkKind::WatchPhone {
        return Err(format!(
            "{} links between iOS devices aren't implemented yet: watch-phone (CoreSimulator's device pairs, #423) and \
             headset-phone (on the host's network) are; a network link is simee's own record, not CoreSimulator's",
            kind.as_str()
        ));
    }
    let at = |role: Role| roles.iter().position(|r| *r == role).map(|i| &sims[i]).expect("plan gives a watch-phone link both roles");
    let (watch, phone) = (at(Role::Watch), at(Role::Phone));
    let pairs = host.pairs()?;
    match link::existing_pair(&watch.udid, &phone.udid, &pairs) {
        Ok(Some(same)) => return Ok((same.clone(), false)),
        Ok(None) => {}
        Err(_) => {
            // Neither the holder's name nor the link id: the caller may not be allowed to see that phone.
            return Err(format!("{} is already paired to another phone; `unlink` it first", watch.name));
        }
    }
    host.can_pair(&watch.udid, &phone.udid)?;
    Ok((host.pair(&watch.udid, &phone.udid)?, true))
}

/// `unlink`: removes the pair `link` names, or every pair of `device` (of `kind`). CoreSimulator
/// may shut the watch down (and erase it) as it unpairs: each teardown says whether the watch, if
/// it ran, was shut down.
fn unlink(host: &mut dyn PairHost, p: &Value) -> Result<Value, String> {
    let kind = opt_kind(p)?;
    let targets: Vec<Pair> = match (str_param(p, "link"), str_param(p, "device")) {
        (Some(id), _) => vec![find_pair(host, id)?],
        (None, Some(q)) => {
            let sim = need_device(host, q)?;
            if kind.is_some_and(|k| k != LinkKind::WatchPhone) {
                Vec::new()
            } else {
                host.pairs()?.into_iter().filter(|p| p.has(&sim.udid)).collect()
            }
        }
        (None, None) => return Err("give `link` (an id `links` lists) or `device` (every link of it)".into()),
    };
    let (mut unlinked, mut teardown, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for pair in &targets {
        let ran = host.device(&pair.watch)?.is_some_and(|s| s.running);
        match host.unpair(&pair.id) {
            Ok(()) => {
                let runs = host.device(&pair.watch)?.is_some_and(|s| s.running);
                unlinked.push(json!(pair.id));
                teardown.push(json!({"id": pair.id, "watch": pair.watch, "shut_down": ran && !runs}));
            }
            Err(e) => {
                errors.push(format!("{}: {e}", pair.id));
                teardown.push(json!({"id": pair.id, "watch": pair.watch, "error": e}));
            }
        }
    }
    if unlinked.is_empty() && !errors.is_empty() {
        return Err(format!("unlink failed: {}", errors.join("; ")));
    }
    Ok(json!({"unlinked": unlinked, "teardown": teardown}))
}

/// `links`: every pair (of `device`, of `kind`, in `state`), the state derived now.
fn links(host: &mut dyn PairHost, p: &Value) -> Result<Value, String> {
    let kind = opt_kind(p)?;
    let state = str_param(p, "state").map(LinkState::parse).transpose()?;
    let device = match str_param(p, "device") {
        Some(q) => Some(need_device(host, q)?.udid),
        None => None,
    };
    if kind.is_some_and(|k| k != LinkKind::WatchPhone) {
        return Ok(json!([]));
    }
    let mut out = Vec::new();
    for pair in host.pairs()?.iter().filter(|p| device.as_deref().is_none_or(|d| p.has(d))) {
        let l = link_json(host, pair)?;
        if state.is_none_or(|s| l["state"] == s.as_str()) {
            out.push(l);
        }
    }
    Ok(Value::Array(out))
}

/// `link_status`: one link (by id, or the only one `device` is in) and what was checked.
fn link_status(host: &mut dyn PairHost, p: &Value) -> Result<Value, String> {
    let pair = match (str_param(p, "link"), str_param(p, "device")) {
        (Some(id), _) => find_pair(host, id)?,
        (None, Some(q)) => {
            let sim = need_device(host, q)?;
            let mut of: Vec<Pair> = host.pairs()?.into_iter().filter(|p| p.has(&sim.udid)).collect();
            match of.len() {
                0 => return Err(format!("{} is in no link", sim.name)),
                1 => of.remove(0),
                n => {
                    let ids: Vec<&str> = of.iter().map(|p| p.id.as_str()).collect();
                    return Err(format!("{} is in {n} links ({}); name one with `link`", sim.name, ids.join(", ")));
                }
            }
        }
        (None, None) => return Err("give `link` (an id `links` lists) or `device`".into()),
    };
    let watch = host.device(&pair.watch)?;
    let phone = host.device(&pair.phone)?;
    let check = |name: &str, ok: bool, detail: &str| json!({"name": name, "ok": ok, "detail": detail});
    let exists = |udid: &str, sim: &Option<Sim>| match sim {
        Some(s) => format!("{} ({udid})", s.name),
        None => format!("{udid} no longer exists"),
    };
    let running = |sim: &Option<Sim>| sim.as_ref().is_some_and(|s| s.running);
    let booted = |sim: &Option<Sim>| if running(sim) { "booted" } else { "shut down" };
    let checks = vec![
        check("watch exists", watch.is_some(), &exists(&pair.watch, &watch)),
        check("phone exists", phone.is_some(), &exists(&pair.phone, &phone)),
        check("watch running", running(&watch), booted(&watch)),
        check("phone running", running(&phone), booted(&phone)),
        check(
            "connected",
            pair.connected,
            if pair.connected { "CoreSimulator has the pair connected" } else { "CoreSimulator connects a pair once both are booted" },
        ),
        check(
            "active",
            pair.active,
            if pair.active {
                "the phone's active watch"
            } else {
                "another watch is the phone's active one: `link` with `active: true` makes this one"
            },
        ),
    ];
    Ok(json!({"link": link_json(host, &pair)?, "checks": checks}))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const PHONE: &str = "17000000-0000-4000-8000-000000000001";
    const PHONE2: &str = "17000000-0000-4000-8000-000000000002";
    const WATCH: &str = "A0000000-0000-4000-8000-000000000001";
    const WATCH2: &str = "A0000000-0000-4000-8000-000000000002";
    const IPAD: &str = "1BAD0000-0000-4000-8000-000000000001";

    /// A fake CoreSimulator device set: its simulators and pairs, as `device_set.plist` would hold
    /// them, and every change asked of it.
    #[derive(Default)]
    struct FakeSet {
        sims: BTreeMap<String, Sim>,
        pairs: Vec<Pair>,
        calls: Vec<String>,
        /// What `testDevicePairingBetweenGizmo:companion:error:` refuses with.
        refuse: Option<String>,
        /// Unpairing shuts the watch down (as CoreSimulator's log strings suggest it does).
        unpair_shuts_down: bool,
        /// What `setActiveDevicePair` fails with.
        refuse_activate: Option<String>,
        /// What unpairing fails with.
        refuse_unpair: Option<String>,
        next: u32,
    }

    impl FakeSet {
        fn with(sims: &[(&str, &str, FormFactor, bool)]) -> FakeSet {
            let mut set = FakeSet::default();
            for (udid, name, form_factor, running) in sims {
                set.sims.insert(
                    (*udid).into(),
                    Sim { udid: (*udid).into(), name: (*name).into(), form_factor: Some(*form_factor), running: *running },
                );
            }
            set
        }

        fn standard() -> FakeSet {
            FakeSet::with(&[
                (PHONE, "iPhone 17", FormFactor::Phone, true),
                (PHONE2, "iPhone 17 Pro", FormFactor::Phone, false),
                (WATCH, "Apple Watch Series 11", FormFactor::Watch, true),
                (WATCH2, "Apple Watch Ultra 3", FormFactor::Watch, false),
                (IPAD, "iPad Pro", FormFactor::Tablet, false),
            ])
        }

        fn changes(&self) -> Vec<&str> {
            self.calls.iter().map(String::as_str).filter(|c| !c.starts_with("check")).collect()
        }
    }

    impl PairHost for FakeSet {
        fn device(&mut self, query: &str) -> Result<Option<Sim>, String> {
            Ok(self.sims.values().find(|s| s.udid.eq_ignore_ascii_case(query) || s.name == query).cloned())
        }
        fn pairs(&mut self) -> Result<Vec<Pair>, String> {
            Ok(self.pairs.clone())
        }
        fn can_pair(&mut self, watch: &str, phone: &str) -> Result<(), String> {
            self.calls.push(format!("check {watch} {phone}"));
            self.refuse.clone().map_or(Ok(()), Err)
        }
        fn pair(&mut self, watch: &str, phone: &str) -> Result<Pair, String> {
            self.calls.push(format!("pair {watch} {phone}"));
            self.next += 1;
            // CoreSimulator makes a phone's first pair its active one.
            let active = !self.pairs.iter().any(|p| p.phone == phone);
            let both = self.sims[watch].running && self.sims[phone].running;
            let pair = Pair {
                id: format!("FA1A0000-0000-4000-8000-{:012}", self.next),
                watch: watch.into(),
                phone: phone.into(),
                active,
                connected: both,
            };
            self.pairs.push(pair.clone());
            Ok(pair)
        }
        fn activate(&mut self, id: &str) -> Result<(), String> {
            self.calls.push(format!("activate {id}"));
            if let Some(e) = &self.refuse_activate {
                return Err(e.clone());
            }
            let phone = self.pairs.iter().find(|p| p.id == id).map(|p| p.phone.clone()).ok_or("no such pair")?;
            for p in self.pairs.iter_mut().filter(|p| p.phone == phone) {
                p.active = p.id == id;
            }
            Ok(())
        }
        fn unpair(&mut self, id: &str) -> Result<(), String> {
            self.calls.push(format!("unpair {id}"));
            if let Some(e) = &self.refuse_unpair {
                return Err(e.clone());
            }
            let i = self.pairs.iter().position(|p| p.id == id).ok_or("no such pair")?;
            let pair = self.pairs.remove(i);
            if self.unpair_shuts_down {
                self.sims.get_mut(&pair.watch).expect("watch").running = false;
            }
            Ok(())
        }
    }

    fn link_of(set: &mut FakeSet, devices: &[&str], extra: Value) -> Result<Value, String> {
        let mut p = json!({"devices": devices});
        if let (Some(p), Some(extra)) = (p.as_object_mut(), extra.as_object()) {
            p.extend(extra.clone());
        }
        run(set, "link", &p).map(|r| r["link"].clone())
    }

    #[test]
    fn link_pairs_a_watch_with_a_phone_and_returns_the_link() {
        let mut set = FakeSet::standard();
        let link = link_of(&mut set, &[WATCH, PHONE], json!({})).expect("paired");
        assert_eq!(set.changes(), [format!("pair {WATCH} {PHONE}")], "one pair, watch then phone");
        let id = set.pairs[0].id.clone();
        assert_eq!(link["id"], json!(id), "the link's id is CoreSimulator's pair UUID");
        assert_eq!(link["kind"], "watch-phone");
        assert_eq!(link["mechanism"], "coresim-pair");
        assert_eq!(link["state"], "active", "both run and CoreSimulator has it connected");
        assert_eq!(link["active"], true);
        assert_eq!(
            link["members"],
            json!([
                {"device": PHONE, "name": "iPhone 17", "platform": "ios", "role": "phone", "running": true},
                {"device": WATCH, "name": "Apple Watch Series 11", "platform": "ios", "role": "watch", "running": true},
            ])
        );
        // The phone first or a name: the same pair.
        let again = link_of(&mut set, &["iPhone 17", "Apple Watch Series 11"], json!({})).expect("again");
        assert_eq!(again, link, "linking the same pair again returns it");
        assert_eq!(set.changes().len(), 1, "and changes nothing more");
    }

    #[test]
    fn links_lists_every_pair_and_filters_by_device_kind_and_state() {
        let mut set = FakeSet::standard();
        link_of(&mut set, &[WATCH, PHONE], json!({})).expect("first");
        link_of(&mut set, &[WATCH2, PHONE], json!({})).expect("second watch on the same phone");
        let all = run(&mut set, "links", &json!({})).expect("links");
        assert_eq!(all.as_array().map(Vec::len), Some(2), "{all}");
        let second = &all.as_array().expect("array").iter().find(|l| l["members"][1]["device"] == WATCH2).expect("second").clone();
        assert_eq!(second["state"], "pending");
        assert_eq!(second["reason"], "Apple Watch Ultra 3 is shut down");
        assert_eq!(second["active"], false, "the phone's first watch stays its active one");
        let of_watch = run(&mut set, "links", &json!({"device": WATCH2})).expect("one device");
        assert_eq!(of_watch, json!([second]));
        assert_eq!(run(&mut set, "links", &json!({"device": PHONE})).expect("phone").as_array().map(Vec::len), Some(2));
        assert_eq!(run(&mut set, "links", &json!({"device": IPAD})).expect("none"), json!([]));
        assert_eq!(run(&mut set, "links", &json!({"state": "pending"})).expect("pending"), json!([second]));
        assert_eq!(run(&mut set, "links", &json!({"kind": "network"})).expect("no network links on iOS"), json!([]));
        assert_eq!(run(&mut set, "links", &json!({"kind": "watch-phone"})).expect("kind").as_array().map(Vec::len), Some(2));
        assert!(run(&mut set, "links", &json!({"state": "up"})).expect_err("bad state").contains("unknown link state"));
        let e = run(&mut set, "links", &json!({"device": "nothing"})).expect_err("no such device");
        assert!(e.contains("no device matches `nothing`"), "{e}");
    }

    #[test]
    fn active_true_makes_the_pair_its_phones_active_one() {
        let mut set = FakeSet::standard();
        link_of(&mut set, &[WATCH, PHONE], json!({})).expect("first");
        let second = link_of(&mut set, &[WATCH2, PHONE], json!({"active": true})).expect("second, active");
        assert_eq!(second["active"], true);
        let first = run(&mut set, "links", &json!({"device": WATCH})).expect("first");
        assert_eq!(first[0]["active"], false, "one active watch per phone");
        // Asking again for the active pair to be active activates nothing more.
        let calls = set.calls.len();
        link_of(&mut set, &[WATCH2, PHONE], json!({"active": true})).expect("again");
        assert_eq!(set.calls.len(), calls);
        // By id, as `pair_activate` takes it.
        let id = first[0]["id"].as_str().expect("id").to_owned();
        let back = run(&mut set, "link", &json!({"link": id, "active": true})).expect("by id");
        assert_eq!(back["link"]["active"], true);
        assert_eq!(set.changes().last().copied(), Some(format!("activate {id}").as_str()));
    }

    #[test]
    fn a_new_pair_whose_activation_fails_is_unpaired_again() {
        let mut set = FakeSet::standard();
        let first = link_of(&mut set, &[WATCH, PHONE], json!({})).expect("first")["id"].as_str().expect("id").to_owned();
        set.refuse_activate = Some("activate failed: the phone is busy".into());
        let e = link_of(&mut set, &[WATCH2, PHONE], json!({"active": true})).expect_err("activation fails");
        assert!(e.contains("unpaired again") && e.contains("the phone is busy"), "{e}");
        let made = "FA1A0000-0000-4000-8000-000000000002";
        assert_eq!(set.changes()[1..], [format!("pair {WATCH2} {PHONE}"), format!("activate {made}"), format!("unpair {made}")]);
        assert_eq!(set.pairs.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), [first.as_str()], "only the pair that was there");

        // A pair that was there before the call stays, whatever its activation does.
        set.pairs[0].active = false;
        let e = run(&mut set, "link", &json!({"link": first, "active": true})).expect_err("by id");
        assert_eq!(e, "activate failed: the phone is busy");
        assert_eq!(set.pairs.len(), 1);
        assert_eq!(set.changes().iter().filter(|c| c.starts_with("unpair")).count(), 1, "only the new pair was unpaired");

        // When unpairing fails too, the error names the pair left behind.
        set.refuse_unpair = Some("unpair failed".into());
        let e = link_of(&mut set, &[WATCH2, PHONE], json!({"active": true})).expect_err("both fail");
        let left = "FA1A0000-0000-4000-8000-000000000003";
        assert!(e.contains(left) && e.contains("unpair failed") && e.contains("`unlink` it"), "{e}");
        assert_eq!(set.pairs.len(), 2);
    }

    #[test]
    fn a_pair_of_the_wrong_form_factors_is_refused_before_anything_changes() {
        let mut set = FakeSet::standard();
        let e = link_of(&mut set, &[WATCH, WATCH2], json!({})).expect_err("two watches");
        assert!(e.contains("Apple Watch Series 11 is a watch and Apple Watch Ultra 3 is a watch"), "{e}");
        let e = link_of(&mut set, &[WATCH, IPAD], json!({"kind": "watch-phone"})).expect_err("an iPad");
        assert_eq!(e, "a watch-phone link pairs one watch with one phone: Apple Watch Series 11 is a watch and iPad Pro is a tablet");
        let e = link_of(&mut set, &[WATCH, IPAD], json!({})).expect_err("an iPad, kind inferred");
        assert!(e.contains("iPad Pro is a tablet"), "{e}");
        let e = link_of(&mut set, &[PHONE, PHONE2], json!({"kind": "network"})).expect_err("network on iOS");
        assert!(e.contains("a network link is simee's own record") && e.contains("watch-phone"), "{e}");
        assert!(link_of(&mut set, &[WATCH], json!({})).expect_err("one").contains("two or more"));
        assert!(link_of(&mut set, &[WATCH, "nothing"], json!({})).expect_err("missing").contains("no device matches `nothing`"));
        assert!(link_of(&mut set, &[WATCH, PHONE], json!({"kind": "pair"})).expect_err("bad kind").contains("unknown link kind"));
        assert!(set.calls.is_empty(), "nothing reached CoreSimulator: {:?}", set.calls);
    }

    #[test]
    fn a_watch_already_paired_with_another_phone_is_refused() {
        let mut set = FakeSet::standard();
        let first = link_of(&mut set, &[WATCH, PHONE], json!({})).expect("first");
        let e = link_of(&mut set, &[WATCH, PHONE2], json!({})).expect_err("already paired");
        let id = first["id"].as_str().expect("id");
        assert_eq!(e, "Apple Watch Series 11 is already paired to another phone; `unlink` it first");
        assert!(!e.contains("iPhone 17") && !e.contains(id), "names neither the phone nor the link: {e}");
        assert_eq!(set.changes().len(), 1, "only the first pair was made");
    }

    #[test]
    fn coresimulators_own_refusal_is_passed_through() {
        let mut set = FakeSet::standard();
        set.refuse = Some("pair failed: Failed to pair (pairs: 1 max: 1)".into());
        let e = link_of(&mut set, &[WATCH, PHONE], json!({})).expect_err("refused");
        assert!(e.contains("(pairs: 1 max: 1)"), "{e}");
        assert!(set.pairs.is_empty() && set.changes().is_empty());
    }

    #[test]
    fn unlink_removes_a_pair_by_id_or_every_pair_of_a_device() {
        let mut set = FakeSet::standard();
        set.unpair_shuts_down = true;
        let a = link_of(&mut set, &[WATCH, PHONE], json!({})).expect("a")["id"].as_str().expect("id").to_owned();
        let b = link_of(&mut set, &[WATCH2, PHONE], json!({})).expect("b")["id"].as_str().expect("id").to_owned();
        let r = run(&mut set, "unlink", &json!({"link": a})).expect("by id");
        assert_eq!(r["unlinked"], json!([a]));
        assert_eq!(r["teardown"], json!([{"id": a, "watch": WATCH, "shut_down": true}]), "the watch ran and CoreSimulator shut it down");
        assert_eq!(run(&mut set, "links", &json!({})).expect("links").as_array().map(Vec::len), Some(1));
        let e = run(&mut set, "unlink", &json!({"link": a})).expect_err("gone");
        assert!(e.contains(&format!("no link `{a}`")), "{e}");
        let r = run(&mut set, "unlink", &json!({"device": PHONE})).expect("every link of the phone");
        assert_eq!(r["unlinked"], json!([b]));
        assert_eq!(r["teardown"][0]["shut_down"], false, "the second watch wasn't running");
        assert_eq!(run(&mut set, "unlink", &json!({"device": PHONE})).expect("none left"), json!({"unlinked": [], "teardown": []}));
        assert_eq!(set.changes().iter().filter(|c| c.starts_with("unpair")).count(), 2);
        assert!(run(&mut set, "unlink", &json!({})).expect_err("nothing named").starts_with("give `link`"));
    }

    #[test]
    fn unlink_by_device_and_another_kind_leaves_the_pair() {
        let mut set = FakeSet::standard();
        link_of(&mut set, &[WATCH, PHONE], json!({})).expect("paired");
        assert_eq!(
            run(&mut set, "unlink", &json!({"device": WATCH, "kind": "network"})).expect("none"),
            json!({"unlinked": [], "teardown": []})
        );
        assert_eq!(set.pairs.len(), 1);
    }

    #[test]
    fn link_status_probes_one_link_with_its_checks() {
        let mut set = FakeSet::standard();
        let id = link_of(&mut set, &[WATCH2, PHONE], json!({})).expect("paired")["id"].as_str().expect("id").to_owned();
        let r = run(&mut set, "link_status", &json!({"device": WATCH2})).expect("status");
        assert_eq!(r["link"]["id"], json!(id));
        let checks: Vec<(String, bool)> = r["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .map(|c| (c["name"].as_str().expect("name").to_owned(), c["ok"].as_bool().expect("ok")))
            .collect();
        let want = [
            ("watch exists", true),
            ("phone exists", true),
            ("watch running", false),
            ("phone running", true),
            ("connected", false),
            ("active", true),
        ];
        assert_eq!(checks, want.map(|(n, ok)| (n.to_owned(), ok)));
        assert_eq!(run(&mut set, "link_status", &json!({"link": id})).expect("by id")["link"]["id"], json!(id));
        link_of(&mut set, &[WATCH, PHONE], json!({})).expect("a second watch");
        let e = run(&mut set, "link_status", &json!({"device": PHONE})).expect_err("two links");
        assert!(e.contains("iPhone 17 is in 2 links") && e.contains("name one with `link`"), "{e}");
        assert!(run(&mut set, "link_status", &json!({"device": IPAD})).expect_err("none").contains("iPad Pro is in no link"));
    }

    #[test]
    fn a_pair_whose_member_is_gone_is_broken() {
        let mut set = FakeSet::standard();
        link_of(&mut set, &[WATCH, PHONE], json!({})).expect("paired");
        set.sims.remove(WATCH);
        let l = run(&mut set, "links", &json!({})).expect("links");
        assert_eq!(l[0]["state"], "broken");
        assert_eq!(l[0]["reason"], format!("{WATCH} no longer exists"));
        assert_eq!(l[0]["members"][1], json!({"device": WATCH, "name": null, "platform": "ios", "role": "watch", "running": false}));
    }

    const VISION: &str = "B0000000-0000-4000-8000-000000000001";

    /// CoreSimulator's set and simee's records on one host, as `call` sees them: the iOS
    /// simulators are in both (the record host sees what CoreSimulator lists), the AVDs only in
    /// the records.
    struct Both {
        set: FakeSet,
        rec: records::fake::FakeRecords,
    }

    impl PairHost for Both {
        fn device(&mut self, query: &str) -> Result<Option<Sim>, String> {
            self.set.device(query)
        }
        fn pairs(&mut self) -> Result<Vec<Pair>, String> {
            self.set.pairs()
        }
        fn can_pair(&mut self, watch: &str, phone: &str) -> Result<(), String> {
            self.set.can_pair(watch, phone)
        }
        fn pair(&mut self, watch: &str, phone: &str) -> Result<Pair, String> {
            self.set.pair(watch, phone)
        }
        fn activate(&mut self, id: &str) -> Result<(), String> {
            self.set.activate(id)
        }
        fn unpair(&mut self, id: &str) -> Result<(), String> {
            self.set.unpair(id)
        }
    }

    impl RecordHost for Both {
        fn device(&mut self, platform: Platform, id: &str) -> Result<Option<Dev>, String> {
            if platform == Platform::Ios {
                return Ok(self.set.device(id)?.map(ios_dev));
            }
            self.rec.device(platform, id)
        }
        fn all(&mut self) -> Result<Vec<Dev>, String> {
            let mut all = self.rec.all()?;
            all.extend(self.set.sims.values().cloned().map(ios_dev));
            Ok(all)
        }
        fn read(&mut self, dev: &Dev) -> Result<Vec<Record>, String> {
            self.rec.read(dev)
        }
        fn update(&mut self, dev: &Dev, change: &mut dyn FnMut(&mut Vec<Record>)) -> Result<(), String> {
            self.rec.update(dev, change)
        }
        fn hold(&mut self, dev: &Dev) -> Result<Box<dyn std::any::Any>, String> {
            self.rec.hold(dev)
        }
        fn forward(&mut self, dev: &Dev, port: u16) -> Result<u16, String> {
            self.rec.forward(dev, port)
        }
        fn host_port_free(&mut self, port: u16) -> bool {
            self.rec.host_port_free(port)
        }
        fn forward_at(&mut self, dev: &Dev, host_port: u16, port: u16) -> Result<(), String> {
            self.rec.forward_at(dev, host_port, port)
        }
        fn remove_forward(&mut self, dev: &Dev, host_port: u16) -> Result<(), String> {
            self.rec.remove_forward(dev, host_port)
        }
        fn forwards(&mut self, dev: &Dev) -> Result<Vec<(u16, u16)>, String> {
            self.rec.forwards(dev)
        }
        fn listening(&mut self, dev: &Dev) -> Result<Vec<u16>, String> {
            self.rec.listening(dev)
        }
        fn wear_facts(&mut self, dev: &Dev) -> Result<wear::WearFacts, String> {
            self.rec.wear_facts(dev)
        }
        fn bt_joined(&mut self, dev: &Dev) -> Option<sim_core::netsim::Joined> {
            self.rec.bt_joined(dev)
        }
        fn companion_dump(&mut self, phone: &Dev) -> Result<String, String> {
            self.rec.companion_dump(phone)
        }
        fn wear_bridge(&mut self, phone: &Dev, watch: &Dev, saved: Option<u16>, taken: &[u16]) -> Result<u16, String> {
            self.rec.wear_bridge(phone, watch, saved, taken)
        }
        fn wear_handshake(&mut self, phone: &Dev, watch: &Dev, wait: std::time::Duration) -> Result<sim_android::wear::Handshake, String> {
            self.rec.wear_handshake(phone, watch, wait)
        }
        fn wear_observe(&mut self, phone: &Dev, watch: &Dev, port: u16, direct: bool) -> Result<wear::WearSeen, String> {
            self.rec.wear_observe(phone, watch, port, direct)
        }
        fn wear_direct_facts(&mut self, dev: &Dev) -> Result<sim_core::wear_direct::Facts, String> {
            self.rec.wear_direct_facts(dev)
        }
        fn wear_direct_prepare(&mut self, phone: &Dev) -> Result<sim_android::wear_direct::Prepared, String> {
            self.rec.wear_direct_prepare(phone)
        }
        fn wear_direct_verify(&mut self, phone: &Dev, watch: &Dev) -> Result<String, String> {
            self.rec.wear_direct_verify(phone, watch)
        }
        fn wear_direct_remove(&mut self, phone: &Dev) -> Result<sim_android::wear_direct::Removed, String> {
            self.rec.wear_direct_remove(phone)
        }
        fn wear_play_facts(&mut self, phone: &Dev, watch: &Dev) -> Result<sim_core::wear_direct::PlayFacts, String> {
            self.rec.wear_play_facts(phone, watch)
        }
        fn wear_play_prepare(&mut self, phone: &Dev) -> Result<sim_android::wear_debug::PlayPrepared, String> {
            self.rec.wear_play_prepare(phone)
        }
        fn wear_unbridge(
            &mut self,
            phone: Option<&Dev>,
            watch: Option<&Dev>,
            port: u16,
            companion: &str,
            others: &[u16],
        ) -> Result<sim_android::wear::Unbridged, String> {
            self.rec.wear_unbridge(phone, watch, port, companion, others)
        }
        fn new_id(&mut self) -> Result<String, String> {
            self.rec.new_id()
        }
        fn now(&mut self) -> String {
            self.rec.now()
        }
    }

    /// The standard set with a Vision Pro, and AVDs: a phone, an Android XR headset, a pair of
    /// glasses and a Wear OS watch, all running but the second phone.
    fn both() -> Both {
        let mut set = FakeSet::standard();
        set.sims.insert(
            VISION.into(),
            Sim { udid: VISION.into(), name: "Apple Vision Pro".into(), form_factor: Some(FormFactor::Vision), running: true },
        );
        let mut rec = records::fake::FakeRecords::with(&[
            (Platform::Android, "pixel", FormFactor::Phone, true),
            (Platform::Android, "pixel2", FormFactor::Phone, false),
            (Platform::Android, "xr", FormFactor::Vision, true),
            (Platform::Android, "glasses", FormFactor::Vision, true),
            (Platform::Android, "glasses2", FormFactor::Vision, true),
            (Platform::Android, "wear", FormFactor::Watch, true),
        ]);
        rec.dev_mut("glasses").glasses = true;
        rec.dev_mut("glasses2").glasses = true;
        Both { set, rec }
    }

    /// What `call` does past `methods::resolve`: an AVD by name, else a simulator by UDID or name.
    fn on(h: &mut Both, method: &str, p: Value) -> Result<Value, String> {
        let lookup = |h: &mut Both, q: &str| -> (Platform, String) {
            if let Some(d) = h.rec.devs.iter().find(|d| d.id.eq_ignore_ascii_case(q)) {
                return (Platform::Android, d.id.clone());
            }
            let udid = h.set.sims.values().find(|s| s.name == q).map_or_else(|| q.to_owned(), |s| s.udid.clone());
            (Platform::Ios, udid)
        };
        let devices: Vec<(Platform, String)> = strings(&p, "devices").iter().map(|q| lookup(h, q)).collect();
        let device = str_param(&p, "device").map(|q| lookup(h, q));
        let mut p = p;
        if !devices.is_empty() {
            p["devices"] = devices.iter().map(|(_, id)| json!(id)).collect();
        }
        if let Some((_, id)) = &device {
            p["device"] = json!(id);
        }
        dispatch(h, method, &p, &devices, device.as_ref())
    }

    fn check_list(status: &Value) -> Vec<(String, bool)> {
        status["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .map(|c| (c["name"].as_str().expect("name").to_owned(), c["ok"].as_bool().expect("ok")))
            .collect()
    }

    #[test]
    fn device_links_give_each_device_its_links_without_asking_a_guest() {
        let mut h = both();
        let headset =
            on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("headset")["link"]["id"].clone();
        let wear = on(&mut h, "link", json!({"devices": ["wear", "pixel"]})).expect("wear")["link"]["id"].clone();
        let pair = on(&mut h, "link", json!({"devices": [WATCH, PHONE]})).expect("pair")["link"]["id"].clone();
        let (calls, observed) = (h.rec.calls.len(), h.rec.observed.len());
        let of = |by: &link::DeviceLinks, platform, id| serde_json::to_value(&by[&link::device_key(platform, id)]).expect("json");

        let by = device_links(&mut h).expect("device links");
        assert_eq!((h.rec.calls.len(), h.rec.observed.len()), (calls, observed), "no forward, file write or guest was asked");
        assert_eq!(
            of(&by, Platform::Android, "PIXEL"),
            json!([
                {"id": headset, "kind": "headset-phone", "role": "phone", "state": "active",
                 "peers": [{"platform": "android", "device": "xr", "role": "headset"}]},
                {"id": wear, "kind": "watch-phone", "role": "phone", "state": "active",
                 "peers": [{"platform": "android", "device": "wear", "role": "watch"}]},
            ])
        );
        assert_eq!(
            of(&by, Platform::Ios, WATCH),
            json!([{"id": pair, "kind": "watch-phone", "role": "watch", "state": "active",
                    "peers": [{"platform": "ios", "device": PHONE, "role": "phone"}]}])
        );
        assert!(!by.contains_key(&link::device_key(Platform::Ios, IPAD)), "a device in no link has no entry");

        // The phone shut down: each link takes the state `links` gives it, the Wear OS pair by its own rule.
        h.rec.dev_mut("pixel").running = false;
        let by = device_links(&mut h).expect("device links");
        let listed = on(&mut h, "links", json!({"device": "pixel"})).expect("links");
        let states: Vec<Value> = listed.as_array().expect("array").iter().map(|l| json!([l["id"], l["state"]])).collect();
        assert_eq!(states, [json!([headset, "pending"]), json!([wear, "broken"])]);
        let quick: Vec<Value> = by[&link::device_key(Platform::Android, "pixel")].iter().map(|l| json!([l.id, l.state])).collect();
        assert_eq!(quick, states, "the same states as `links`");
    }

    #[test]
    fn put_links_names_a_devices_links_and_an_empty_list_for_none() {
        let mut h = both();
        let id = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"]["id"].clone();
        let by = device_links(&mut h).expect("device links");
        let mut pixel = json!({"udid": "Pixel", "platform": "android", "name": "Pixel"});
        put_links(&by, &mut pixel);
        assert_eq!(pixel["links"][0]["id"], id, "{pixel}");
        assert_eq!(pixel["links"][0]["peers"][0]["device"], "xr");
        let mut ipad = json!({"udid": IPAD, "platform": "ios"});
        put_links(&by, &mut ipad);
        assert_eq!(ipad["links"], json!([]), "in no link");
        let mut odd = json!({"udid": "pixel"});
        put_links(&by, &mut odd);
        assert_eq!(odd, json!({"udid": "pixel"}), "no platform, no key: left as it was");
    }

    #[test]
    fn an_android_xr_headset_and_a_phone_link_with_net_forward() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"].clone();
        assert_eq!(link["id"], "lnk-00000001");
        assert_eq!(link["kind"], "headset-phone", "inferred from vision + phone");
        assert_eq!(link["mechanism"], "net-forward");
        assert_eq!(link["state"], "active");
        assert_eq!(link["active"], Value::Null, "only a watch pair has an active one");
        assert_eq!(link["since"], "2026-11-28T12:00:00Z");
        assert_eq!(
            link["members"],
            json!([
                {"device": "pixel", "name": "pixel", "platform": "android", "role": "phone", "running": true},
                {"device": "xr", "name": "xr", "platform": "android", "role": "headset", "running": true},
            ])
        );
        assert_eq!(link["forwards"], json!([{"device": "xr", "port": 8080, "host_port": 41001}]));
        assert_eq!(h.rec.changes(), ["forward xr 8080 -> 41001"]);
        for member in ["pixel", "xr"] {
            let copy = h.rec.copy(Platform::Android, member);
            assert_eq!(copy.len(), 1, "{member} keeps a copy");
            assert_eq!((copy[0].id.as_str(), copy[0].rev), ("lnk-00000001", 1));
        }
        assert!(h.set.calls.is_empty(), "nothing reached CoreSimulator");

        // The same devices again: the same link, its forward kept, nothing written.
        let calls = h.rec.calls.len();
        let again = on(&mut h, "link", json!({"devices": ["pixel", "xr"], "kind": "headset-phone"})).expect("again")["link"].clone();
        assert_eq!(again, link);
        assert_eq!(h.rec.calls.len(), calls, "linking again changes nothing more");
        assert_eq!(on(&mut h, "links", json!({})).expect("links"), json!([link]));
        assert_eq!(on(&mut h, "links", json!({"device": "xr"})).expect("of xr"), json!([link]));
        assert_eq!(on(&mut h, "links", json!({"device": "pixel2"})).expect("none"), json!([]));
        assert_eq!(on(&mut h, "links", json!({"kind": "watch-phone"})).expect("kind"), json!([]));
    }

    #[test]
    fn a_network_link_joins_both_platforms_and_forwards_the_android_members_ports() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": ["pixel", PHONE, "xr"], "kind": "network", "ports": {"pixel": [8080]}}))
            .expect("linked")["link"]
            .clone();
        assert_eq!((link["kind"].as_str(), link["mechanism"].as_str()), (Some("network"), Some("net-forward")), "{link}");
        assert_eq!(link["state"], "active");
        let members: Vec<(&str, &str, &str)> = link["members"]
            .as_array()
            .expect("members")
            .iter()
            .map(|m| (m["device"].as_str().unwrap_or(""), m["platform"].as_str().unwrap_or(""), m["role"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(members, [("pixel", "android", "peer"), (PHONE, "ios", "peer"), ("xr", "android", "peer")]);
        assert_eq!(link["forwards"], json!([{"device": "pixel", "port": 8080, "host_port": 41001}]));
        assert!(h.set.calls.is_empty(), "nothing reached CoreSimulator: {:?}", h.set.calls);
        for (platform, member) in [(Platform::Android, "pixel"), (Platform::Ios, PHONE), (Platform::Android, "xr")] {
            assert_eq!(h.rec.copy(platform, member).len(), 1, "{member} keeps a copy");
        }
        // Linking the same devices again changes nothing; every member lists it.
        let calls = h.rec.calls.len();
        let again = on(&mut h, "link", json!({"devices": [PHONE, "xr", "pixel"], "kind": "network"})).expect("again")["link"].clone();
        assert_eq!(again["id"], link["id"]);
        assert_eq!(h.rec.calls.len(), calls);
        assert_eq!(on(&mut h, "links", json!({"device": PHONE, "kind": "network"})).expect("links")[0]["id"], link["id"]);
        // A member shut down leaves it pending; the status checks the forward.
        h.rec.listening.insert("pixel".into(), vec![8080]);
        let status = on(&mut h, "link_status", json!({"link": link["id"]})).expect("status");
        assert_eq!(status["link"]["state"], "active", "{status}");
        assert!(on(&mut h, "unlink", json!({"link": link["id"]})).expect("unlink")["unlinked"].as_array().is_some_and(|u| u.len() == 1));
        assert!(h.rec.forwards.is_empty(), "its forward went with it");
    }

    #[test]
    fn a_network_link_of_simulators_forwards_nothing_and_ports_name_only_android_members() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": [PHONE, IPAD], "kind": "network"})).expect("linked")["link"].clone();
        assert_eq!(link["mechanism"], "network", "the host's own network: {link}");
        assert_eq!(link["state"], "pending", "the iPad is shut down: {link}");
        assert!(h.rec.forwards.is_empty() && h.set.calls.is_empty());
        let e = on(&mut h, "link", json!({"devices": ["pixel", PHONE], "kind": "network", "ports": {PHONE: [80]}})).expect_err("iOS port");
        assert!(e.contains("iPhone 17 is an iOS simulator") && e.contains("127.0.0.1:<port>"), "{e}");
        assert!(h.rec.forwards.is_empty(), "nothing forwarded");
        // Three devices name no pair kind; a network link says so.
        let e = on(&mut h, "link", json!({"devices": ["pixel", PHONE, "xr"]})).expect_err("no kind");
        assert!(e.contains("give kind `network`"), "{e}");
    }

    /// `delete` of `device` through [`delete_unlinking`], the deleter recording that it ran.
    fn delete_on(h: &mut Both, device: (Platform, &str), deleted: &mut bool) -> Result<Value, String> {
        delete_unlinking(h, &(device.0, device.1.to_owned()), |_| {
            *deleted = true;
            Ok(Value::Null)
        })
    }

    #[test]
    fn delete_unlinks_a_stopped_member_everywhere_first_and_reports_it() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        h.rec.dev_mut("pixel").running = false;
        let mut deleted = false;
        let r = delete_on(&mut h, (Platform::Android, "pixel"), &mut deleted).expect("deleted");
        assert!(deleted);
        assert_eq!(r["unlinked"], json!(["lnk-00000001"]), "{r}");
        assert_eq!(r["teardown"][0]["id"], "lnk-00000001", "{r}");
        assert!(h.rec.copy(Platform::Android, "xr").is_empty(), "the peer's copy went with it");
        assert_eq!(on(&mut h, "links", json!({})).expect("links"), json!([]), "no broken link is left");
    }

    #[test]
    fn delete_of_a_device_in_no_link_returns_what_delete_does() {
        let mut h = both();
        let mut deleted = false;
        assert_eq!(delete_on(&mut h, (Platform::Android, "pixel2"), &mut deleted), Ok(Value::Null));
        assert!(deleted);
        // A device simee can't read (or doesn't know) goes straight to `delete`, which says why.
        let mut deleted = false;
        assert_eq!(delete_on(&mut h, (Platform::Android, "gone"), &mut deleted), Ok(Value::Null));
        assert!(deleted);
    }

    #[test]
    fn delete_of_a_running_member_keeps_its_links_for_delete_to_refuse() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("linked");
        let r = delete_unlinking(&mut h, &(Platform::Android, "pixel".into()), |_| Err("pixel is running; shut it down first".into()));
        assert_eq!(r, Err("pixel is running; shut it down first".into()));
        assert_eq!(h.rec.copy(Platform::Android, "pixel").len(), 1, "the link stays");
    }

    #[test]
    fn delete_unpairs_an_ios_watch_and_refuses_when_coresimulator_wont() {
        let mut h = both();
        let pair = on(&mut h, "link", json!({"devices": [WATCH2, PHONE2]})).expect("paired")["link"]["id"].clone();
        h.set.refuse_unpair = Some("busy".into());
        let mut deleted = false;
        let e = delete_on(&mut h, (Platform::Ios, WATCH2), &mut deleted).expect_err("refused");
        assert!(e.starts_with("Apple Watch Ultra 3 wasn't deleted: removing its links failed: unlink failed:"), "{e}");
        assert!(!deleted, "nothing was deleted");
        assert_eq!(h.set.pairs.len(), 1);

        h.set.refuse_unpair = None;
        let r = delete_on(&mut h, (Platform::Ios, WATCH2), &mut deleted).expect("deleted");
        assert!(deleted);
        assert_eq!(r["unlinked"], json!([pair]), "{r}");
        assert!(h.set.pairs.is_empty());
    }

    #[test]
    fn a_delete_that_fails_after_unlinking_says_the_links_went() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("linked");
        h.rec.dev_mut("xr").running = false;
        let e = delete_unlinking(&mut h, &(Platform::Android, "xr".into()), |_| Err("the AVD is locked".into())).expect_err("failed");
        assert_eq!(e, "the AVD is locked (its links lnk-00000001 were removed first)");
    }

    #[test]
    fn a_new_device_links_to_its_companion_with_the_kind_inferred_or_given() {
        let mut h = both();
        let link = link_pair(&mut h, &(Platform::Ios, WATCH2.into()), &(Platform::Ios, PHONE2.into()), &json!({})).expect("paired");
        assert_eq!(link["kind"], "watch-phone", "{link}");
        assert_eq!(h.set.pairs.len(), 1);

        let link =
            link_pair(&mut h, &(Platform::Android, "xr".into()), &(Platform::Android, "pixel2".into()), &json!({"kind": "headset-phone"}))
                .expect("linked");
        assert_eq!((link["kind"].as_str(), link["mechanism"].as_str()), (Some("headset-phone"), Some("net-forward")));

        // A pair the member rules refuse fails before anything changes; `create` then deletes the device.
        let e = link_pair(&mut h, &(Platform::Ios, IPAD.into()), &(Platform::Ios, PHONE.into()), &json!({})).expect_err("refused");
        assert!(!e.is_empty());
        assert_eq!(h.set.pairs.len(), 1);
    }

    fn reconcile(h: &mut Both) -> Vec<String> {
        records::reconcile_forwards(&mut h.rec, &mut Default::default())
    }

    fn host_ports(h: &Both, member: &str) -> Vec<(String, u16, Option<u16>)> {
        let mut out: Vec<_> =
            h.rec.copy(Platform::Android, member)[0].params.forwards.iter().map(|f| (f.device.clone(), f.port, f.host_port)).collect();
        out.sort();
        out
    }

    #[test]
    fn a_booted_member_gets_its_dropped_forwards_back_on_the_ports_the_peer_dials() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080], "pixel": [9000]}})).expect("linked");
        h.rec.listening.insert("xr".into(), vec![8080]);
        h.rec.listening.insert("pixel".into(), vec![9000]);
        let saved = host_ports(&h, "xr");
        assert_eq!(saved.iter().filter_map(|f| f.2).count(), 2);
        assert!(reconcile(&mut h).is_empty(), "forwards that are up are left alone");

        // The adb server restarts: its forwards are gone.
        let before = h.rec.forwards.clone();
        h.rec.forwards.clear();
        h.rec.calls.clear();
        let said = reconcile(&mut h);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said.iter().all(|l| l.contains("saved host port")), "{said:?}");
        let mut again = h.rec.forwards.clone();
        again.sort();
        let mut want = before;
        want.sort();
        assert_eq!(again, want, "each forward is back on its own host port");
        for member in ["pixel", "xr"] {
            assert_eq!(h.rec.copy(Platform::Android, member)[0].rev, 1, "{member}'s record didn't change");
            assert_eq!(host_ports(&h, member), saved);
        }
        let status = on(&mut h, "link_status", json!({"device": "xr"})).expect("status");
        assert_eq!(status["link"]["state"], "active", "{status}");

        // Reconciling again changes nothing.
        let calls = h.rec.calls.len();
        assert!(reconcile(&mut h).is_empty());
        assert_eq!(h.rec.calls.len(), calls);
    }

    #[test]
    fn a_saved_host_port_that_is_taken_is_reported_broken_not_moved() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        let saved = host_ports(&h, "xr");
        let port = saved[0].2.expect("a host port");
        // Another forward holds it after the restart.
        h.rec.forwards.clear();
        h.rec.forwards.push(("other".into(), port, 5555));
        h.rec.calls.clear();
        let said = reconcile(&mut h);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("link lnk-00000001 is broken") && said[0].contains(&format!("saved host port {port}")), "{said:?}");
        assert_eq!(h.rec.forwards, [("other".to_owned(), port, 5555)], "nothing was moved or added");
        for member in ["pixel", "xr"] {
            assert_eq!(h.rec.copy(Platform::Android, member)[0].rev, 1);
            assert_eq!(host_ports(&h, member), saved, "the saved port stays what the peer dials");
        }
        let status = on(&mut h, "link_status", json!({"device": "xr"})).expect("status");
        assert_eq!(status["link"]["state"], "broken", "{status}");
        assert!(status["link"]["reason"].as_str().is_some_and(|r| r.contains("is taken")), "{status}");

        // A program that is not adb holds it: the same.
        h.rec.forwards.clear();
        h.rec.taken.push(port);
        assert!(reconcile(&mut h)[0].contains("is broken"));
        assert_eq!(on(&mut h, "link_status", json!({"device": "xr"})).expect("status")["link"]["state"], "broken");
    }

    #[test]
    fn linking_again_after_an_adb_restart_forwards_the_saved_port_not_a_new_one() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        let saved = host_ports(&h, "xr");
        h.rec.forwards.clear();
        h.rec.calls.clear();
        let again = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("linked again");
        assert_eq!(again["link"]["forwards"], json!([{"device": "xr", "port": 8080, "host_port": saved[0].2}]));
        assert_eq!(h.rec.forwards, [("xr".to_owned(), saved[0].2.expect("saved"), 8080)]);
        assert_eq!(h.rec.calls, [format!("forward xr 8080 -> {} (saved)", saved[0].2.expect("saved"))]);
        for member in ["pixel", "xr"] {
            assert_eq!(h.rec.copy(Platform::Android, member)[0].rev, 1, "the record didn't change");
            assert_eq!(host_ports(&h, member), saved);
        }
    }

    #[test]
    fn linking_again_when_the_saved_port_is_taken_says_broken_and_moves_nothing() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        let saved = host_ports(&h, "xr");
        let port = saved[0].2.expect("saved");
        h.rec.forwards.clear();
        h.rec.forwards.push(("other".into(), port, 5555));
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect_err("taken");
        assert!(e.contains("is broken") && e.contains(&format!("saved host port {port}")) && e.contains("unlink"), "{e}");
        assert_eq!(h.rec.forwards, [("other".to_owned(), port, 5555)], "no other port was taken");
        for member in ["pixel", "xr"] {
            assert_eq!(host_ports(&h, member), saved);
            assert_eq!(h.rec.copy(Platform::Android, member)[0].rev, 1);
        }
    }

    #[test]
    fn a_failed_forward_list_takes_back_the_forwards_made_before_it() {
        let mut h = both();
        h.rec.dev_mut("xr").running = false;
        h.rec.dev_mut("pixel").running = false;
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080], "pixel": [9000]}})).expect("linked shut down");
        for d in ["xr", "pixel"] {
            h.rec.dev_mut(d).running = true;
        }
        // The member whose forward is handled last can't list: whichever it is, nothing may leak.
        let last = h.rec.copy(Platform::Android, "xr")[0].params.forwards.last().expect("forwards").device.clone();
        h.rec.refuse_list = vec![last];
        let said = reconcile(&mut h);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("failed") && said[0].contains("forward --list"), "{said:?}");
        assert!(h.rec.forwards.is_empty(), "leaked: {:?}", h.rec.forwards);
        assert_eq!(h.rec.copy(Platform::Android, "xr")[0].rev, 1);
    }

    #[test]
    fn a_forward_with_no_saved_port_gets_one_when_its_member_boots() {
        let mut h = both();
        h.rec.dev_mut("xr").running = false;
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked while shut down");
        assert_eq!(host_ports(&h, "xr")[0].2, None);
        h.rec.calls.clear();
        assert!(reconcile(&mut h).is_empty(), "nothing to forward on a device that isn't running");
        assert!(h.rec.calls.is_empty());
        assert_eq!(h.rec.copy(Platform::Android, "xr")[0].rev, 1);
        h.rec.dev_mut("xr").running = true;
        assert_eq!(reconcile(&mut h).len(), 1);
        for member in ["pixel", "xr"] {
            assert_eq!(h.rec.copy(Platform::Android, member)[0].rev, 2, "{member} saved the new port");
            assert_eq!(host_ports(&h, member)[0].2, Some(41001));
        }
    }

    #[test]
    fn a_failed_forward_is_said_and_leaves_the_record_as_it_was() {
        let mut h = both();
        h.rec.dev_mut("xr").running = false;
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        h.rec.dev_mut("xr").running = true;
        h.rec.refuse_forward = Some("adb: device offline".into());
        let said = reconcile(&mut h);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("failed") && said[0].contains("device offline"), "{said:?}");
        assert_eq!(h.rec.copy(Platform::Android, "xr")[0].rev, 1);
        // A copy that can't be written takes the forward it made back down.
        h.rec.refuse_forward = None;
        h.rec.refuse_update = vec!["xr".into(), "pixel".into()];
        assert_eq!(reconcile(&mut h).len(), 1);
        assert!(h.rec.forwards.is_empty(), "{:?}", h.rec.forwards);
    }

    #[test]
    fn a_link_with_a_deleted_member_is_said_once_not_on_every_boot() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        h.rec.devs.retain(|d| d.id != "xr");
        h.rec.forwards.clear();
        let mut stale = Default::default();
        let said = records::reconcile_forwards(&mut h.rec, &mut stale);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("stale") && said[0].contains("xr no longer exists") && said[0].contains("unlink"), "{said:?}");
        assert!(records::reconcile_forwards(&mut h.rec, &mut stale).is_empty(), "said once");
        assert!(h.rec.forwards.is_empty());
    }

    #[test]
    fn link_status_says_which_ports_are_forwarded_and_listen() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080], "pixel": [9000]}})).expect("linked");
        h.rec.listening.insert("xr".into(), vec![8080]);
        let status = on(&mut h, "link_status", json!({"device": "xr"})).expect("status");
        let want = [
            ("phone exists", true),
            ("headset exists", true),
            ("phone running", true),
            ("headset running", true),
            // `ports` in the order its keys sort.
            ("forward pixel:9000", true),
            ("pixel listens on 9000", false),
            ("forward xr:8080", true),
            ("xr listens on 8080", true),
        ];
        assert_eq!(check_list(&status), want.map(|(n, ok)| (n.to_owned(), ok)));
        assert_eq!(
            status["checks"][6]["detail"],
            "127.0.0.1:41002 on the host, 10.0.2.2:41002 from the other device, reaches xr's port 8080"
        );
        assert_eq!(status["link"]["state"], "pending", "a forwarded port nothing listens on yet");
        assert_eq!(status["link"]["reason"], "nothing in pixel listens on 9000 yet");

        h.rec.listening.insert("pixel".into(), vec![9000]);
        let status = on(&mut h, "link_status", json!({"link": "lnk-00000001"})).expect("by id");
        assert_eq!(status["link"]["state"], "active");

        // An adb server restart drops the forwards: the probe sees it, the files don't.
        h.rec.forwards.clear();
        let status = on(&mut h, "link_status", json!({"device": "pixel"})).expect("status");
        assert_eq!(status["link"]["state"], "pending");
        assert!(status["link"]["reason"].as_str().expect("reason").contains("tcp:41001 to pixel's port 9000 is gone"), "{status}");
        assert_eq!(on(&mut h, "links", json!({})).expect("links")[0]["state"], "active", "`links` reads the files only");
        // Linking again forwards them again on the same host ports.
        let again = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("again")["link"].clone();
        assert_eq!(
            again["forwards"],
            json!([{"device": "pixel", "port": 9000, "host_port": 41001}, {"device": "xr", "port": 8080, "host_port": 41002}])
        );
        assert_eq!(h.rec.copy(Platform::Android, "xr")[0].rev, 1, "the saved ports are unchanged");
        assert_eq!(on(&mut h, "link_status", json!({"device": "xr"})).expect("status")["link"]["state"], "active");
    }

    #[test]
    fn a_shut_down_member_leaves_its_port_unforwarded_until_linked_again() {
        let mut h = both();
        h.rec.dev_mut("xr").running = false;
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": 8080}})).expect("linked")["link"].clone();
        assert_eq!((link["state"].as_str(), link["reason"].as_str()), (Some("pending"), Some("xr is shut down")));
        assert_eq!(link["forwards"], json!([{"device": "xr", "port": 8080, "host_port": null}]));
        assert!(h.rec.changes().is_empty(), "no forward on a device that isn't running");
        h.rec.dev_mut("xr").running = true;
        let listed = on(&mut h, "links", json!({})).expect("links");
        assert_eq!(listed[0]["state"], "pending");
        assert!(listed[0]["reason"].as_str().expect("reason").starts_with("xr's port 8080 isn't forwarded"), "{listed}");
        let status = on(&mut h, "link_status", json!({"device": "xr"})).expect("status");
        assert_eq!(check_list(&status)[4], ("forward xr:8080".to_owned(), false));
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("again")["link"].clone();
        assert_eq!((link["state"].as_str(), &link["forwards"][0]["host_port"]), (Some("active"), &json!(41001)));
        // Ports the call names replace the ones the link had.
        let link =
            on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"pixel": [5000]}})).expect("other ports")["link"].clone();
        assert_eq!(link["forwards"], json!([{"device": "pixel", "port": 5000, "host_port": 41002}]));
        assert_eq!(h.rec.changes().last().copied(), Some("remove xr 41001"));
    }

    #[test]
    fn a_wear_os_pair_is_linked_listed_reported_and_unlinked_through_the_methods() {
        let mut h = both();
        let made = on(&mut h, "link", json!({"devices": ["wear", "pixel"]})).expect("pair")["link"].clone();
        assert_eq!((made["kind"].as_str(), made["state"].as_str()), (Some("watch-phone"), Some("active")), "{made}");
        let id = made["id"].as_str().expect("id").to_owned();
        let listed = on(&mut h, "links", json!({"device": "wear"})).expect("links");
        assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
        let status = on(&mut h, "link_status", json!({"device": "pixel"})).expect("status");
        assert_eq!(status["link"]["id"], json!(id));
        let gone = on(&mut h, "unlink", json!({"device": "wear"})).expect("unlink");
        assert_eq!(gone["unlinked"], json!([id]));
        assert_eq!(on(&mut h, "links", json!({})).expect("links"), json!([]));
        assert!(h.rec.files.is_empty());
    }

    #[test]
    fn a_phone_has_one_glasses_link_and_is_free_again_after_unlink() {
        let mut h = both();
        let first =
            on(&mut h, "link", json!({"devices": ["glasses", "pixel"]})).expect("link")["link"]["id"].as_str().expect("id").to_string();
        let e = on(&mut h, "link", json!({"devices": ["glasses2", "pixel"]})).expect_err("second glasses");
        assert_eq!(e, format!("pixel is already linked to glasses ({first}): a phone has one glasses link; `unlink` it first"));
        // The same pair again is the link itself; a headset (not glasses) and a watch are unaffected.
        let again = on(&mut h, "link", json!({"devices": ["glasses", "pixel"]})).expect("same pair")["link"]["id"].clone();
        assert_eq!(again, first.as_str());
        let headset = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("headset")["link"].clone();
        assert_eq!(headset["mechanism"], "net-forward");
        // After unlink the phone takes other glasses.
        on(&mut h, "unlink", json!({"link": first})).expect("unlink");
        let second = on(&mut h, "link", json!({"devices": ["glasses2", "pixel"]})).expect("relink")["link"].clone();
        assert_eq!(second["mechanism"], "bt-netsim");
    }

    #[test]
    fn glasses_link_over_bluetooth_once_both_join_the_links_netsim_group() {
        let mut h = both();
        let e = on(&mut h, "link", json!({"devices": ["glasses", "pixel"], "ports": {"glasses": [8080]}})).expect_err("ports");
        assert!(e.contains("leave out `ports`"), "{e}");
        let l = on(&mut h, "link", json!({"devices": ["glasses", "pixel"]})).expect("link")["link"].clone();
        let id = l["id"].as_str().expect("test").to_string();
        assert_eq!((l["kind"].as_str(), l["mechanism"].as_str()), (Some("headset-phone"), Some("bt-netsim")));
        // Both were running with the built-in controller: they restart to join.
        assert_eq!(l["state"], "pending");
        assert_eq!(
            l["reason"],
            format!("pixel and glasses run without the link's Bluetooth: restart them to join netsim group {id} (emu joins at boot)")
        );
        assert_eq!(l["bluetooth"]["group"], id.as_str());
        assert!(h.rec.forwards.is_empty(), "nothing is forwarded");
        // After the restarts both joined; the phone hasn't paired yet.
        let joined = |addr: &str| sim_core::netsim::Joined {
            group: id.clone(),
            instance: sim_core::netsim::instance_for_group(&id),
            pid: 42,
            tcp_port: 6000,
            address: addr.into(),
            emu_pid: 7,
            started: false,
        };
        h.rec.joined.insert("pixel".into(), joined("BB:BB:BB:00:00:01"));
        h.rec.joined.insert("glasses".into(), joined("BB:BB:BB:00:00:02"));
        h.rec.companion.insert("pixel".into(), "Companion Device Associations: \n".into());
        let l = on(&mut h, "links", json!({"device": "glasses"})).expect("links")[0].clone();
        assert_eq!(l["state"], "active");
        assert_eq!(l["bluetooth"]["paired"], false);
        assert!(l["needs"].as_str().expect("test").contains("open the Glasses app"), "{}", l["needs"]);
        assert_eq!(l["bluetooth"]["members"][1]["address"], "BB:BB:BB:00:00:02");
        // The Glasses app paired them.
        h.rec.companion.insert(
            "pixel".into(),
            "  Association{mId=1, mDeviceMacAddress=bb:bb:bb:00:00:02, mDeviceProfile='android.app.role.COMPANION_DEVICE_GLASSES', mRevoked=false}\n".into(),
        );
        let s = on(&mut h, "link_status", json!({"link": id})).expect("status");
        assert_eq!(s["link"]["bluetooth"]["paired"], true);
        assert!(s["link"]["needs"].is_null());
        assert!(s["checks"].as_array().expect("test").iter().any(|c| c["name"] == "glasses on the link's Bluetooth" && c["ok"] == true));
        // A member that comes back without the group says so.
        h.rec.joined.remove("pixel");
        let s = on(&mut h, "link_status", json!({"link": id})).expect("status");
        assert_eq!(s["link"]["state"], "pending");
    }

    #[test]
    fn other_android_kinds_and_wrong_members_are_refused_before_anything_changes() {
        let mut h = both();
        let e = on(&mut h, "link", json!({"devices": ["xr", "wear"], "kind": "headset-phone"})).expect_err("a watch");
        assert_eq!(e, "a headset-phone link pairs one headset with one phone: xr is a vision and wear is a watch");
        let e = on(&mut h, "link", json!({"devices": ["xr", PHONE]})).expect_err("cross-platform");
        assert!(e.starts_with("only network links cross platforms"), "{e}");
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "active": true})).expect_err("active");
        assert!(e.contains("a headset-phone link has none"), "{e}");
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"wear": [1]}})).expect_err("ports of another");
        assert!(e.contains("`ports` names `wear`"), "{e}");
        h.rec.refuse_forward = Some("adb: error: cannot bind listener".into());
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect_err("forward fails");
        assert_eq!(e, "forwarding xr's port 8080: adb: error: cannot bind listener");
        assert!(h.rec.files.is_empty() && h.rec.changes().is_empty() && h.set.calls.is_empty());
    }

    #[test]
    fn a_copy_that_cant_be_written_is_written_by_the_next_link_and_one_written_nowhere_takes_its_forwards_back() {
        let mut h = both();
        h.rec.refuse_update = vec!["pixel".into()];
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect_err("pixel's copy");
        assert!(e.contains("was saved with xr but not with pixel: read-only file system"), "{e}");
        assert_eq!(h.rec.forwards.len(), 1, "the link exists in xr's copy and holds its forward");
        h.rec.refuse_update.clear();
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("again")["link"].clone();
        assert_eq!(h.rec.copy(Platform::Android, "pixel")[0].id, link["id"].as_str().expect("id"), "the missing copy is written");
        assert_eq!(h.rec.copy(Platform::Android, "pixel")[0].rev, 1, "the same record, not a new revision");

        let mut h = both();
        h.rec.refuse_update = vec!["xr".into(), "pixel".into()];
        let e = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect_err("no copy");
        assert!(e.contains("lnk-00000001 wasn't saved"), "{e}");
        assert!(h.rec.forwards.is_empty(), "nothing records the forward, so it went");
        assert_eq!(h.rec.changes(), ["forward xr 8080 -> 41001", "remove xr 41001"]);
    }

    #[test]
    fn a_device_whose_copy_cant_be_read_hides_no_other_link() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"].clone();
        h.rec.refuse_read = vec!["wear".into()];
        assert_eq!(on(&mut h, "links", json!({})).expect("links"), json!([link]), "wear is skipped, not the listing");
        let id = link["id"].as_str().expect("id");
        assert!(on(&mut h, "link_status", json!({"link": id})).is_ok());
        assert!(on(&mut h, "link", json!({"link": id})).is_ok());
    }

    #[test]
    fn a_member_whose_own_copy_is_gone_finds_its_links_in_its_peers_copies() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"].clone();
        h.rec.files.remove(&records::fake::key(Platform::Android, "pixel"));
        assert_eq!(on(&mut h, "links", json!({"device": "pixel"})).expect("of pixel"), json!([link]));
        assert_eq!(on(&mut h, "link_status", json!({"device": "pixel"})).expect("status")["link"]["id"], link["id"]);
        let out = on(&mut h, "unlink", json!({"device": "pixel"})).expect("unlinked");
        assert_eq!(out["unlinked"], json!([link["id"]]));
        assert!(h.rec.copy(Platform::Android, "xr").is_empty(), "the peer's copy goes too");
        assert!(h.rec.forwards.is_empty());
    }

    #[test]
    fn unlink_removes_only_forwards_the_adb_server_still_has_as_the_links() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"].clone();
        // xr rebooted (its forward dropped) and another forward got the host port.
        h.rec.forwards = vec![("xr".into(), 41001, 9999)];
        let calls = h.rec.changes().len();
        let out = on(&mut h, "unlink", json!({"link": link["id"]})).expect("unlinked");
        assert_eq!(out["teardown"], json!([{"id": link["id"]}]), "no error for a forward already gone");
        assert_eq!(h.rec.changes().len(), calls, "the other forward on 41001 is left alone");
        assert_eq!(h.rec.forwards.len(), 1);
    }

    #[test]
    fn a_lock_timeout_partway_through_an_unlink_keeps_what_was_unlinked() {
        let mut h = both();
        let first = on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("linked")["link"]["id"].clone();
        on(&mut h, "link", json!({"devices": ["xr", "pixel2"]})).expect("linked");
        let targets = records::every(&mut h.rec).expect("records");
        assert_eq!(targets.len(), 2);
        h.rec.refuse_hold = vec!["pixel2".into()];
        let partial = records::unlink(&mut h.rec, &targets).expect_err("the second record's lock times out");
        assert_eq!(partial.unlinked, std::slice::from_ref(&first), "the first record was unlinked");
        assert_eq!(partial.teardown, [json!({"id": first})]);
        assert!(partial.error.contains("timed out waiting for the link lock"), "{}", partial.error);
        let left = records::every(&mut h.rec).expect("records");
        assert_eq!(left.len(), 1, "only the second record remains");
    }

    #[test]
    fn link_holds_every_members_link_lock_in_one_order() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        on(&mut h, "link", json!({"devices": ["pixel", "xr"]})).expect("again");
        assert_eq!(h.rec.held, ["pixel", "xr", "pixel", "xr"], "sorted, whatever order the call names them in");
    }

    #[test]
    fn an_ios_headset_and_phone_link_on_the_host_network() {
        let mut h = both();
        let link = on(&mut h, "link", json!({"devices": [VISION, PHONE]})).expect("linked")["link"].clone();
        assert_eq!((link["kind"].as_str(), link["mechanism"].as_str()), (Some("headset-phone"), Some("network")));
        assert_eq!(link["state"], "active");
        assert!(link.get("forwards").is_none(), "nothing is forwarded on the host network");
        assert_eq!(
            link["members"],
            json!([
                {"device": PHONE, "name": "iPhone 17", "platform": "ios", "role": "phone", "running": true},
                {"device": VISION, "name": "Apple Vision Pro", "platform": "ios", "role": "headset", "running": true},
            ])
        );
        assert!(h.set.calls.is_empty(), "CoreSimulator has no headset pairs: nothing asked of it");
        assert_eq!(h.rec.copy(Platform::Ios, VISION).len(), 1);
        let status = on(&mut h, "link_status", json!({"device": "Apple Vision Pro"})).expect("status");
        let want =
            [("phone exists", true), ("headset exists", true), ("phone running", true), ("headset running", true), ("host network", true)];
        assert_eq!(check_list(&status), want.map(|(n, ok)| (n.to_owned(), ok)));
        let e = on(&mut h, "link", json!({"devices": [VISION, PHONE], "ports": {"Apple Vision Pro": [8080]}})).expect_err("ports");
        assert!(e.starts_with("iOS simulators share the host's network"), "{e}");
        h.set.sims.get_mut(VISION).expect("vision").running = false;
        let listed = on(&mut h, "links", json!({"device": PHONE})).expect("links");
        assert_eq!((listed[0]["state"].as_str(), listed[0]["reason"].as_str()), (Some("pending"), Some("Apple Vision Pro is shut down")));
    }

    #[test]
    fn watch_pairs_and_records_list_unlink_and_report_together() {
        let mut h = both();
        let pair = on(&mut h, "link", json!({"devices": [WATCH, PHONE]})).expect("watch")["link"].clone();
        assert_eq!(pair["mechanism"], "coresim-pair", "a watch still pairs through CoreSimulator");
        let headset = on(&mut h, "link", json!({"devices": [VISION, PHONE]})).expect("headset")["link"].clone();
        let all = on(&mut h, "links", json!({})).expect("links");
        assert_eq!(all, json!([pair, headset]));
        assert_eq!(on(&mut h, "links", json!({"kind": "headset-phone"})).expect("kind"), json!([headset]));
        let e = on(&mut h, "link_status", json!({"device": PHONE})).expect_err("two links");
        assert!(e.starts_with("iPhone 17 is in 2 links (lnk-00000001, FA1A0000-"), "{e}");
        assert_eq!(on(&mut h, "link_status", json!({"device": WATCH})).expect("the pair")["link"]["id"], pair["id"]);
        assert_eq!(on(&mut h, "link_status", json!({"device": VISION})).expect("the record")["link"]["id"], headset["id"]);

        let r = on(&mut h, "unlink", json!({"device": PHONE, "kind": "headset-phone"})).expect("headsets only");
        assert_eq!(r, json!({"unlinked": [headset["id"]], "teardown": [{"id": headset["id"]}]}));
        assert!(h.rec.copy(Platform::Ios, PHONE).is_empty() && h.rec.copy(Platform::Ios, VISION).is_empty());
        assert_eq!(h.set.pairs.len(), 1, "the watch pair stays");
        let r = on(&mut h, "unlink", json!({"device": PHONE})).expect("the rest");
        assert_eq!(r["unlinked"], json!([pair["id"]]));
        assert_eq!(on(&mut h, "links", json!({})).expect("none"), json!([]));
        assert!(on(&mut h, "link_status", json!({"device": VISION})).expect_err("none").contains("Apple Vision Pro is in no link"));
    }

    #[test]
    fn unlink_by_id_removes_the_forwards_and_every_copy() {
        let mut h = both();
        let id = on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked")["link"]["id"]
            .as_str()
            .expect("id")
            .to_owned();
        let r = on(&mut h, "unlink", json!({"link": id})).expect("unlinked");
        assert_eq!(r, json!({"unlinked": [id], "teardown": [{"id": id}]}));
        assert!(h.rec.forwards.is_empty() && h.rec.files.is_empty(), "forwards and both copies gone");
        assert_eq!(h.rec.changes().last().copied(), Some("remove xr 41001"));
        assert!(on(&mut h, "unlink", json!({"link": id})).expect_err("gone").contains(&format!("no link `{id}`")));
        assert_eq!(on(&mut h, "unlink", json!({"device": "xr"})).expect("none"), json!({"unlinked": [], "teardown": []}));
    }

    #[test]
    fn a_member_gone_breaks_the_link_and_a_clones_copy_is_ignored() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"]})).expect("linked");
        // A clone of pixel copies its file; it isn't a member, so its copy names another device.
        let text = h.rec.files[&records::fake::key(Platform::Android, "pixel")].clone();
        h.rec.files.insert(records::fake::key(Platform::Android, "pixel2"), text);
        assert_eq!(on(&mut h, "links", json!({"device": "pixel2"})).expect("clone"), json!([]));
        assert_eq!(on(&mut h, "links", json!({})).expect("links").as_array().map(Vec::len), Some(1));

        h.rec.devs.retain(|d| d.id != "xr");
        let listed = on(&mut h, "links", json!({})).expect("links");
        assert_eq!((listed[0]["state"].as_str(), listed[0]["reason"].as_str()), (Some("broken"), Some("xr no longer exists")));
        assert_eq!(
            listed[0]["members"][1],
            json!({"device": "xr", "name": null, "platform": "android", "role": "headset", "running": false})
        );
        let e = on(&mut h, "link", json!({"link": "lnk-00000001"})).expect_err("broken");
        assert_eq!(e, "link lnk-00000001 is broken: xr no longer exists; `unlink` it");
        let r = on(&mut h, "unlink", json!({"link": "lnk-00000001"})).expect("unlink clears it");
        assert_eq!(r["unlinked"], json!(["lnk-00000001"]));
    }

    #[test]
    fn the_higher_rev_of_two_copies_wins() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("linked");
        // xr's copy was written by a later call that pixel's write missed.
        let mut newer = h.rec.copy(Platform::Android, "xr");
        newer[0].rev = 7;
        newer[0].params.forwards[0].port = 9000;
        newer[0].params.forwards[0].host_port = None;
        h.rec.files.insert(records::fake::key(Platform::Android, "xr"), records::file_text(&newer).expect("text"));
        let listed = on(&mut h, "links", json!({"device": "pixel"})).expect("of pixel");
        assert_eq!(listed[0]["forwards"][0]["port"], 9000, "pixel's own copy is older");
        // Linking by id again writes the winner back to both.
        on(&mut h, "link", json!({"link": "lnk-00000001"})).expect("again");
        assert_eq!(h.rec.copy(Platform::Android, "pixel")[0].rev, 8);
    }

    #[test]
    fn the_docs_and_schemas_agree_with_the_method_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let Ok(api) = std::fs::read_to_string(root.join("docs/api.md")) else {
            eprintln!("skipped: not in the simee workspace, so docs/api.md isn't here");
            return;
        };
        for (method, params, doc) in crate::METHODS.iter().filter(|(m, ..)| is_method(m)) {
            let platforms: Vec<&str> = crate::platforms(method).iter().map(|p| p.label()).collect();
            let row = format!("| `{method}` | {} | {} | {} |", platforms.join(", "), params.replace('|', "\\|"), doc.replace('|', "\\|"));
            assert!(api.contains(&row), "docs/api.md's row for `{method}` differs from METHODS; it should be\n{row}");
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

    fn ids(list: &[Companion]) -> Vec<&str> {
        list.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn companions_split_into_the_phone_before_and_the_rest_after() {
        let mut h = both();
        on(&mut h, "link", json!({"devices": ["xr", "pixel"], "ports": {"xr": [8080]}})).expect("headset");
        on(&mut h, "link", json!({"devices": [WATCH, PHONE]})).expect("pair");
        on(&mut h, "link", json!({"devices": [VISION, PHONE]})).expect("ios headset");
        let of = |h: &mut Both, p: Platform, id: &str| companions(h, &(p, id.to_owned())).expect("companions");
        // The headset depends on its phone; the phone's own companions come after it.
        let (before, after) = of(&mut h, Platform::Android, "xr");
        assert_eq!((ids(&before), ids(&after)), (vec!["pixel"], Vec::<&str>::new()));
        assert_eq!(before[0].role, "phone");
        let (before, after) = of(&mut h, Platform::Android, "pixel");
        assert_eq!((ids(&before), ids(&after)), (Vec::<&str>::new(), vec!["xr"]));
        // iOS: a watch pair (CoreSimulator's) and a headset record around one phone.
        let (before, after) = of(&mut h, Platform::Ios, WATCH);
        assert_eq!((ids(&before), ids(&after)), (vec![PHONE], Vec::<&str>::new()));
        let (before, after) = of(&mut h, Platform::Ios, PHONE);
        assert!(before.is_empty());
        assert_eq!(ids(&after), [VISION, WATCH]);
        assert_eq!(after[1].name, "Apple Watch Series 11");
        let (before, after) = of(&mut h, Platform::Ios, IPAD);
        assert!(before.is_empty() && after.is_empty(), "an unlinked device has none");
        // A name (what `resolve` leaves on a host with no AVDs) finds the same pair as the UDID.
        let (before, after) = of(&mut h, Platform::Ios, "Apple Watch Series 11");
        assert_eq!((ids(&before), ids(&after)), (vec![PHONE], Vec::<&str>::new()));
    }

    #[test]
    fn boot_around_boots_in_dependency_order_and_reports_failures() {
        let c = |id: &str, role: &str| Companion { platform: Platform::Android, id: id.into(), name: id.into(), role: role.into() };
        let (phone, watch, headset) = (c("pixel", "phone"), c("wear", "watch"), c("xr", "headset"));
        let log = std::cell::RefCell::new(Vec::<String>::new());
        let boot = |x: &Companion| {
            log.borrow_mut().push(x.id.clone());
            if x.id == "wear" { Err("no space".to_owned()) } else { Ok(json!({"admission": {"verdict": "admit"}})) }
        };
        let main = || {
            log.borrow_mut().push("main".into());
            Ok(Value::Null)
        };
        let r = boot_around(std::slice::from_ref(&phone), &[watch.clone(), headset], boot, main).expect("main booted");
        assert_eq!(*log.borrow(), ["pixel", "main", "wear", "xr"], "the phone, then the device, then the rest");
        let report = r["companions"].as_array().expect("report");
        assert_eq!((report[0]["device"].as_str(), report[0]["booted"].as_bool()), (Some("pixel"), Some(true)));
        assert_eq!((report[1]["device"].as_str(), report[1]["booted"].as_bool()), (Some("wear"), Some(false)));
        assert_eq!(report[1]["error"], "no space", "a companion that failed is reported, not fatal");
        assert_eq!(report[2]["booted"], true);
        assert_eq!(report[0]["admission"]["verdict"], "admit", "each companion's admission is reported with it");
        assert!(report[1].get("admission").is_none());

        // The device itself failing is the call's error, and nothing depending on it boots.
        log.borrow_mut().clear();
        let e = boot_around(
            &[phone],
            &[watch],
            |x| {
                log.borrow_mut().push(x.id.clone());
                Ok(Value::Null)
            },
            || Err("boom".into()),
        )
        .expect_err("main failed");
        assert_eq!((e.as_str(), log.borrow().as_slice()), ("boom", ["pixel".to_owned()].as_slice()));
    }
}
