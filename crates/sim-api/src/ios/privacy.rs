//! `privacy` on iOS (#2470): grant, revoke and deny through CoreSimulator's
//! `setPrivacyAccessForService:` (deny is revoke: TCC's `denied`, no prompt), reset through its
//! `resetPrivacyAccessForService:` (the row goes; the next request prompts), and every action
//! read back from the device's own stores in process: TCC's `access` table (`Library/TCC/TCC.db`,
//! read-only through the system's libsqlite3, no `sqlite3` spawn, as `trust_store.rs` does) and
//! locationd's `clients.plist` for the two location services, which aren't TCC rows.
//!
//! `notifications` is neither: SpringBoard's BulletinBoard server keeps it, in memory and in
//! `VersionedSectionInfo.plist` ([`ios_notification_settings`]). A change asks that server through simee's in-device
//! tool (`native/notifytool.m`), so it needs a booted device, takes effect at once and leaves the
//! file to its owner; a read is of the file, booted or not. `simctl privacy` has no such service.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use sim_core::device::{
    DeviceState, NOTIFICATIONS_SERVICE, PrivacyAction, PrivacyState, location_client_key, location_state, privacy_granted, privacy_service,
    privacy_service_name, tcc_services, tcc_state, unknown_privacy_service,
};
use sim_core::form_factor::FormFactor;
use sim_core::ios_notification_settings::{self, Authorization};
use sim_coresim::Device;

use crate::params::{err, need_str, str_param};
use crate::prefs::plist::{self, Plist};

/// How long a statement waits for tccd's lock.
const BUSY: Duration = Duration::from_secs(5);
/// How long a change may take to show in the stores (locationd writes its plist after the call).
const SETTLE: Duration = Duration::from_secs(3);

/// What changes a notification authorization in the device, and the entitlement SpringBoard checks.
const NOTIFY_SOURCE: &str = include_str!("../../native/notifytool.m");
const NOTIFY_ENTITLEMENTS: &str = include_str!("../../native/notifytool.entitlements");
/// How long that tool may take: it gives SpringBoard 10 s to take the change.
const NOTIFY_LIMIT: Duration = Duration::from_secs(20);

/// The TCC row `grant all` writes.
const ALL: &str = "kTCCServiceAll";

/// The two location services, by simee's name and the identifier the privacy call takes.
const LOCATION: [(&str, &str); 2] = [("location", "__CoreLocationWhenInUse"), ("location-always", "__CoreLocationAlways")];

/// The services `simctl privacy` takes (its own list; anything else is CoreSimulator's alone).
const STOCK_SERVICES: [&str; 13] = [
    "all",
    "calendar",
    "contacts-limited",
    "contacts",
    "location",
    "location-always",
    "photos-add",
    "photos",
    "media-library",
    "microphone",
    "motion",
    "reminders",
    "siri",
];

/// What `simctl privacy` can't do for `action` on `service`, if anything: a read changes nothing
/// and has no stock tool (it reads the same stores), so only a change is checked.
fn stock_refusal(action: PrivacyAction, service: &str) -> Option<String> {
    (action != PrivacyAction::Read && !STOCK_SERVICES.contains(&service))
        .then(|| format!("`simctl privacy` has no service `{service}` (it takes {})", STOCK_SERVICES.join(", ")))
}

/// `privacy`'s stock path, checked before anything reaches the device. A change needs a booted
/// device, `simctl` and a service `simctl privacy` knows; a read needs none of them.
pub(crate) fn stock_check(device: &Device, p: &Value) -> Result<(), String> {
    let action = PrivacyAction::parse(need_str(p, "action")?)?;
    if action == PrivacyAction::Read {
        return Ok(());
    }
    if device.state() != sim_core::device::DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", device.info().name));
    }
    super::simctl_found()?;
    stock_refusal(action, need_str(p, "service")?).map_or(Ok(()), Err)
}

/// Serves `privacy` on one device through CoreSimulator (native).
pub(crate) fn call(device: &Device, p: &Value) -> Result<Value, String> {
    serve(device, p, false)
}

/// Serves `privacy` on one device through `simctl privacy` (stock); the read-back is the same.
pub(crate) fn call_stock(device: &Device, p: &Value) -> Result<Value, String> {
    serve(device, p, true)
}

/// Runs `simctl privacy <verb> <service> <bundle>` on `device`.
fn simctl_privacy(device: &Device, verb: &str, service: &str, bundle: &str) -> Result<(), String> {
    let mut cmd = super::simctl_for(device);
    cmd.args(["privacy", &device.info().udid, verb, service, bundle]);
    super::stock_read(cmd, "simctl privacy").map(drop)
}

fn serve(device: &Device, p: &Value, stock: bool) -> Result<Value, String> {
    let action = PrivacyAction::parse(need_str(p, "action")?)?;
    let name = match action {
        PrivacyAction::Read => str_param(p, "service").unwrap_or("all"),
        _ => need_str(p, "service")?,
    };
    let bundle = need_str(p, "bundle_id")?;
    let service = privacy_service(name).ok_or_else(|| unknown_privacy_service(name))?;
    match (action, stock) {
        (PrivacyAction::Read, _) => {}
        (_, false) if service == NOTIFICATIONS_SERVICE => set_notifications(device, action, bundle)?,
        (_, true) => simctl_privacy(device, stock_verb(action), name, bundle)?,
        (PrivacyAction::Grant, false) => device.set_privacy(&service, bundle, true).map_err(err)?,
        (PrivacyAction::Revoke | PrivacyAction::Deny, false) => device.set_privacy(&service, bundle, false).map_err(err)?,
        (PrivacyAction::Reset, false) => device.reset_privacy(&service, bundle).map_err(err)?,
    }
    let data = device.data_path();
    let read = || read_states(Path::new(&data), bundle, &service);
    // What one named service should read after the change; `all` is read back as it is.
    let want = match action {
        PrivacyAction::Revoke => Some(PrivacyState::Denied),
        other => other.expected(),
    }
    .filter(|_| service != ALL);
    let deadline = Instant::now() + SETTLE;
    let states = loop {
        let states = read()?;
        let now = states.values().next().and_then(|s| s["state"].as_str()).unwrap_or_default().to_owned();
        match want {
            Some(w) if now != w.as_str() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Some(w) if now != w.as_str() => {
                return Err(format!("{name} reads {now} for {bundle} after `{}` (wanted {})", action.as_str(), w.as_str()));
            }
            _ => break states,
        }
    };
    Ok(answer(bundle, name, action, states, super::is_installed(device, bundle)))
}

/// `privacy`'s answer. TCC keeps a row for an app that isn't there, and `simctl privacy` takes one, so
/// a permission can be set before the install; `installed: false` says that is what happened.
fn answer(bundle: &str, name: &str, action: PrivacyAction, states: Map<String, Value>, installed: Option<bool>) -> Value {
    // A state that couldn't be read isn't a granted one.
    let granted = privacy_granted(action, states.values().map(|s| s["state"].as_str().unwrap_or_default()));
    let mut v = json!({"bundle_id": bundle, "service": name, "action": action.as_str(), "granted": granted, "states": states});
    if installed == Some(false) {
        v["installed"] = json!(false);
    }
    v
}

/// The `simctl privacy` verb for `action` (deny is revoke: TCC's `denied`).
fn stock_verb(action: PrivacyAction) -> &'static str {
    match action {
        PrivacyAction::Grant => "grant",
        PrivacyAction::Reset => "reset",
        _ => "revoke",
    }
}

/// Changes `bundle`'s notification authorization through SpringBoard, in the booted `device`.
fn set_notifications(device: &Device, action: PrivacyAction, bundle: &str) -> Result<(), String> {
    let info = device.info();
    if !matches!(info.form_factor, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)) {
        return Err(format!("unavailable: an app's notifications can be changed on an iPhone or iPad; {} is neither", info.name));
    }
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", info.name));
    }
    let tool = built_notify_tool(sim_netshape::Sdk::for_runtime(&info.runtime_id)?)?.display().to_string();
    // The tool's words for them; `revoke` is `deny`, as it is for TCC.
    let word = match action {
        PrivacyAction::Grant => "grant",
        PrivacyAction::Reset => "reset",
        _ => "deny",
    };
    let out = device.exec_within(&tool, &[word.to_owned(), bundle.to_owned()], &[], NOTIFY_LIMIT).map_err(err)?;
    ios_notification_settings::tool_answer(&out.stdout, &out.stderr)
}

/// The notification settings tool for `sdk`, built on first use with its entitlement linked into
/// `__TEXT,__entitlements`.
pub(super) fn built_notify_tool(sdk: sim_netshape::Sdk) -> Result<PathBuf, String> {
    sim_netshape::entitled_tool(sdk, "notifytool", NOTIFY_SOURCE, NOTIFY_ENTITLEMENTS, &["-framework", "Foundation"])
}

/// `bundle`'s notification authorization and settings on the device whose data directory is `data`
/// ([`Device::data_path`]), read on the host: the device may be shut down and the app not installed.
/// An app that never asked, and a device that never kept any, read as not determined with no settings.
pub(crate) fn notification_authorization(data: &Path, bundle: &str) -> Result<Authorization, String> {
    let file = data.join(ios_notification_settings::STORE);
    let mut tries = 0;
    loop {
        tries += 1;
        let failed = match std::fs::read(&file) {
            Ok(bytes) => match ios_notification_settings::read(&bytes, bundle) {
                Ok(found) => return Ok(found),
                Err(e) => e,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Authorization::NEVER_ASKED),
            Err(e) => e.to_string(),
        };
        // SpringBoard may be writing it.
        if tries == 3 {
            return Err(format!("{}: {failed}", file.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Each service's state for `bundle`: the one `service` names, or for `kTCCServiceAll` every
/// named TCC service, both location services, notifications and any other TCC row the app has.
fn read_states(data: &Path, bundle: &str, service: &str) -> Result<Map<String, Value>, String> {
    let notifications = || {
        notification_authorization(data, bundle).map(|a| {
            let mut v = a.to_json();
            v["service"] = json!(NOTIFICATIONS_SERVICE);
            v
        })
    };
    if service == NOTIFICATIONS_SERVICE {
        return Ok(Map::from_iter([("notifications".to_owned(), notifications()?)]));
    }
    let rows = tcc_rows(&data.join("Library/TCC/TCC.db"), bundle)?;
    let row = |id: &str| rows.iter().find(|(s, _)| s == id).map(|(_, v)| *v);
    // `grant all` writes one kTCCServiceAll row, which stands for every service without its own.
    let tcc = |id: &str| {
        let (auth, via_all) = match row(id) {
            Some(v) => (Some(v), false),
            None => (row(ALL), row(ALL).is_some()),
        };
        let mut v = json!({"service": id, "state": tcc_state(auth).as_str(), "auth_value": auth});
        if via_all {
            v["via"] = json!(ALL);
        }
        v
    };
    let location = || location_authorization(&data.join("Library/Caches/locationd/clients.plist"), bundle);
    let mut out = Map::new();
    if let Some((short, _)) = LOCATION.iter().find(|(_, id)| *id == service) {
        let a = location()?;
        out.insert((*short).into(), loc(short, a));
        return Ok(out);
    }
    if service != ALL {
        out.insert(privacy_service_name(service).unwrap_or(service).into(), tcc(service));
        return Ok(out);
    }
    for (short, id) in tcc_services() {
        out.insert(short.into(), tcc(id));
    }
    let a = location()?;
    for (short, _) in LOCATION {
        out.insert(short.into(), loc(short, a));
    }
    // One store that can't be read doesn't take the others' answers with it.
    let notifications = notifications().unwrap_or_else(|why| json!({"service": NOTIFICATIONS_SERVICE, "state": null, "error": why}));
    out.insert("notifications".into(), notifications);
    for (id, _) in &rows {
        if id != ALL && privacy_service_name(id).is_none() {
            out.insert(id.clone(), tcc(id));
        }
    }
    Ok(out)
}

fn loc(short: &str, authorization: Option<i64>) -> Value {
    let id = LOCATION.iter().find(|(s, _)| *s == short).map_or("", |(_, id)| *id);
    json!({"service": id, "state": location_state(short == "location-always", authorization).as_str(), "authorization": authorization})
}

/// The app's TCC rows (service, auth_value). A device whose database isn't there yet has none.
fn tcc_rows(db: &Path, bundle: &str) -> Result<Vec<(String, i64)>, String> {
    if !db.exists() {
        return Ok(Vec::new());
    }
    let why = |e: rusqlite::Error| format!("{}: {e}", db.display());
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(why)?;
    conn.busy_timeout(BUSY).map_err(why)?;
    let mut stmt =
        conn.prepare("SELECT service, auth_value FROM access WHERE client = ?1 AND client_type = 0 ORDER BY service").map_err(why)?;
    let rows = stmt.query_map([bundle], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(why)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(why)
}

/// The app's `Authorization` in locationd's `clients.plist`; none when the file, the app's entry
/// or the key isn't there (never asked, or reset).
fn location_authorization(file: &Path, bundle: &str) -> Result<Option<i64>, String> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let doc = plist::decode(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(match doc.get(&location_client_key(bundle)).and_then(|c| c.get("Authorization")) {
        Some(Plist::Integer(n)) => i64::try_from(*n).ok(),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-privacy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Library/TCC")).expect("tcc dir");
        std::fs::create_dir_all(d.join("Library/Caches/locationd")).expect("locationd dir");
        d
    }

    /// Puts sim-core's recorded notification settings in the data directory `d`.
    fn with_notifications(d: &Path) {
        let file = d.join(ios_notification_settings::STORE);
        std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
        let recorded =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata/ios-notification-settings/VersionedSectionInfo.plist");
        std::fs::copy(recorded, file).expect("store");
    }

    #[test]
    fn notifications_are_read_by_name_and_with_all() {
        let d = device("notifications");
        let read = |app: &str, service: &str| read_states(&d, app, service).expect("states");
        let never = json!({"service": NOTIFICATIONS_SERVICE, "state": "not_determined", "settings": null});
        assert_eq!(read("com.example.allowed", NOTIFICATIONS_SERVICE)["notifications"], never, "no store yet");
        with_notifications(&d);
        let one = read("com.example.allowed", NOTIFICATIONS_SERVICE);
        assert_eq!(
            (one.len(), &one["notifications"]["state"], &one["notifications"]["settings"]["alert"]),
            (1, &json!("granted"), &json!(true))
        );
        assert_eq!(read("com.example.denied", ALL)["notifications"]["state"], "denied");
        assert_eq!(read("com.example.app", ALL)["notifications"], never);
        assert!(!read("com.example.allowed", "kTCCServiceCamera").contains_key("notifications"));
        // A store of another format: an error by name, and with all a state that says it wasn't read.
        std::fs::write(d.join(ios_notification_settings::STORE), b"not a plist").expect("write");
        let why = read_states(&d, "com.example.app", NOTIFICATIONS_SERVICE).expect_err("unreadable");
        assert!(why.contains("VersionedSectionInfo.plist"), "{why}");
        let all = read("com.example.app", ALL);
        assert_eq!((&all["notifications"]["state"], &all["camera"]["state"]), (&Value::Null, &json!("granted")));
        assert!(all["notifications"]["error"].as_str().expect("why").contains("property list"));
        let unread = Map::from_iter([("notifications".to_owned(), all["notifications"].clone())]);
        assert_eq!(answer("com.example.app", "all", PrivacyAction::Read, unread, None)["granted"], false);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_notification_tool_carries_the_entitlement_springboard_checks() {
        assert!(NOTIFY_ENTITLEMENTS.contains("<key>com.apple.bulletinboard.settings</key>"));
        assert!(
            NOTIFY_SOURCE.contains("instancesRespondToSelector") && NOTIFY_SOURCE.contains("setSectionInfo:forSectionID:withCompletion:")
        );
    }

    /// A data directory with tccd's `access` table (its key columns) and locationd's plist.
    fn device(name: &str) -> std::path::PathBuf {
        let d = dir(name);
        let conn = Connection::open(d.join("Library/TCC/TCC.db")).expect("create");
        conn.execute_batch(
            "CREATE TABLE access(service TEXT NOT NULL, client TEXT NOT NULL, client_type INTEGER NOT NULL, \
             auth_value INTEGER NOT NULL, auth_reason INTEGER NOT NULL);
             INSERT INTO access VALUES('kTCCServiceCamera','com.example.app',0,2,4);
             INSERT INTO access VALUES('kTCCServicePhotos','com.example.app',0,0,4);
             INSERT INTO access VALUES('kTCCServicePhotos','com.other',0,2,4);
             INSERT INTO access VALUES('kTCCServiceLiverpool','com.example.app',0,2,4);",
        )
        .expect("rows");
        let clients = Plist::Dict(vec![(
            "icom.example.app:".into(),
            Plist::Dict(vec![("Authorization".into(), Plist::Integer(2)), ("BundleId".into(), Plist::String("com.example.app".into()))]),
        )]);
        std::fs::write(d.join("Library/Caches/locationd/clients.plist"), plist::encode(&clients).expect("encode")).expect("write");
        d
    }

    #[test]
    fn a_read_says_granted_when_it_is_and_names_an_app_that_is_not_installed() {
        let d = device("granted");
        let read = |service: &str| {
            let states = read_states(&d, "com.example.app", service).expect("states");
            answer("com.example.app", "x", PrivacyAction::Read, states, Some(true))
        };
        assert_eq!(read("kTCCServiceCamera")["granted"], true);
        assert_eq!(read("kTCCServicePhotos")["granted"], false);
        assert_eq!(read("kTCCServiceMicrophone")["granted"], false, "never asked");
        assert_eq!(read(ALL)["granted"], false, "not every service is");
        assert!(read(ALL).get("installed").is_none());
        let states = read_states(&d, "com.example.app", "kTCCServiceCamera").expect("states");
        let v = answer("com.example.app", "camera", PrivacyAction::Reset, states, Some(false));
        assert_eq!((v["granted"].clone(), v["installed"].clone()), (json!(false), json!(false)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reads_tcc_rows_and_locationd_for_one_app() {
        let d = device("read");
        let one = read_states(&d, "com.example.app", "kTCCServiceCamera").expect("camera");
        assert_eq!(one["camera"], json!({"service": "kTCCServiceCamera", "state": "granted", "auth_value": 2}));
        let photos = read_states(&d, "com.example.app", "kTCCServicePhotos").expect("photos");
        assert_eq!(photos["photos"]["state"], "denied", "this app's row, not com.other's");
        let mic = read_states(&d, "com.example.app", "kTCCServiceMicrophone").expect("mic");
        assert_eq!(mic["microphone"], json!({"service": "kTCCServiceMicrophone", "state": "not_determined", "auth_value": null}));
        let loc = read_states(&d, "com.example.app", "__CoreLocationAlways").expect("loc");
        assert_eq!(loc["location-always"]["state"], "limited", "when in use held");
        let all = read_states(&d, "com.example.app", "kTCCServiceAll").expect("all");
        assert_eq!(all["location"]["state"], "granted");
        assert_eq!(all["kTCCServiceLiverpool"]["state"], "granted", "a row simee has no name for, by its identifier");
        assert_eq!(all["calendar"]["state"], "not_determined");
        assert!(all.get("all").is_none());
        // A kTCCServiceAll row stands for every service without its own row, and isn't listed.
        let conn = Connection::open(d.join("Library/TCC/TCC.db")).expect("open");
        conn.execute("INSERT INTO access VALUES('kTCCServiceAll','com.example.app',0,2,4)", []).expect("all row");
        let all = read_states(&d, "com.example.app", ALL).expect("all");
        assert_eq!(all["calendar"], json!({"service": "kTCCServiceCalendar", "state": "granted", "auth_value": 2, "via": ALL}));
        assert_eq!(all["photos"]["state"], "denied", "its own row wins");
        assert!(all.get(ALL).is_none());
        // A device that never wrote either store reads as never asked.
        let empty = dir("empty");
        let none = read_states(&empty, "com.example.app", "kTCCServiceAll").expect("empty");
        assert!(none.values().all(|s| s["state"] == "not_determined"), "{none:?}");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&empty);
    }
}

#[cfg(test)]
mod stock_tests {
    use super::*;

    #[test]
    fn stock_maps_deny_to_revoke() {
        assert_eq!(stock_verb(PrivacyAction::Grant), "grant");
        assert_eq!(stock_verb(PrivacyAction::Revoke), "revoke");
        assert_eq!(stock_verb(PrivacyAction::Deny), "revoke", "TCC's denied is what revoke records");
        assert_eq!(stock_verb(PrivacyAction::Reset), "reset");
    }

    #[test]
    fn stock_refuses_the_services_simctl_lacks_for_a_change_only() {
        for name in STOCK_SERVICES {
            assert_eq!(stock_refusal(PrivacyAction::Grant, name), None, "{name}");
        }
        for action in [PrivacyAction::Grant, PrivacyAction::Revoke, PrivacyAction::Deny, PrivacyAction::Reset] {
            let why = stock_refusal(action, "camera").expect("simctl has no camera");
            assert!(why.contains("no service `camera`") && why.contains("photos-add"), "{why}");
            assert!(stock_refusal(action, "kTCCServiceFocus").is_some());
            assert!(stock_refusal(action, "notifications").expect("simctl has none").contains("no service `notifications`"));
        }
        assert_eq!(stock_refusal(PrivacyAction::Read, "camera"), None, "a read uses no tool");
    }
}
