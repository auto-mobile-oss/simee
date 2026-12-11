//! `app_links` on iOS (#3052): an app's associated domains as `swcd` holds them, and simee's
//! override that routes a universal link to the app without the domain's
//! `apple-app-site-association` file. `swcd`'s database (`swc.db`, a keyed archive in its data
//! container) is read and changed here; `sim_core::swc` says what it holds and what to change,
//! and `ios.rs` stops `swcd` around a write (it rereads the file when it starts, and a running
//! `swcd` would write its own copy back). Builds on every host; only macOS calls it outside tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::app_links::{Call, Request};
use sim_core::swc::{self, Change};

use crate::prefs::plist::{self, Plist};

/// `swcd`'s database under a device's data directory:
/// `Containers/Data/InternalDaemon/<uuid>/com.apple.SharedWebCredentials/swc.db`.
pub(crate) fn db_path(data: &Path) -> Result<PathBuf, String> {
    let daemons = data.join("Containers/Data/InternalDaemon");
    let dirs = std::fs::read_dir(&daemons).map_err(|e| format!("no daemon containers in the device's data ({e}): boot it once"))?;
    dirs.filter_map(Result::ok)
        .map(|d| d.path().join("com.apple.SharedWebCredentials/swc.db"))
        .find(|p| p.is_file())
        .ok_or_else(|| "swcd hasn't written its database yet (it does within a minute of a boot or an install)".into())
}

/// A property list as JSON in the form an XML one takes (`sim_core::plist::xml_to_json`): a
/// reference is `{"CF$UID": n}`, data its base64 text, a date its seconds since 2001.
pub(crate) fn to_json(p: &Plist) -> Value {
    match p {
        Plist::Bool(b) => json!(b),
        Plist::Integer(n) => i64::try_from(*n).map_or_else(|_| json!(n.to_string()), |n| json!(n)),
        Plist::Real(f) | Plist::Date(f) => json!(f),
        Plist::Real32(f) => json!(f64::from(*f)),
        Plist::Data(b) => json!(base64::engine::general_purpose::STANDARD.encode(b)),
        Plist::String(s) => json!(s),
        Plist::Array(a) => Value::Array(a.iter().map(to_json).collect()),
        Plist::Dict(d) => Value::Object(d.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
        Plist::Other { native: "uid", raw } => json!({"CF$UID": raw.parse::<u64>().unwrap_or(0)}),
        Plist::Other { .. } => Value::Null,
    }
}

fn uid(n: usize) -> Plist {
    Plist::Other { native: "uid", raw: n.to_string() }
}

/// Sets `key` in a dictionary, adding it if missing.
fn put(dict: &mut Plist, key: &str, value: Plist) -> Result<(), String> {
    let Plist::Dict(entries) = dict else { return Err("swc.db: an entry isn't a dictionary".into()) };
    match entries.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v = value,
        None => entries.push((key.to_owned(), value)),
    }
    Ok(())
}

/// Carries out `changes` on the archive (`json` is its [`to_json`] form): new objects (a pattern
/// list, a date) are appended to `$objects`, so no other entry's shared object changes.
pub(crate) fn apply(archive: &mut Plist, json: &Value, changes: &[Change]) -> Result<(), String> {
    let pattern_data = plist::encode(&Plist::Array(vec![Plist::Data(swc::PATTERN_ALL.to_vec())]))?;
    let Plist::Dict(top) = archive else { return Err("swc.db isn't a keyed archive".into()) };
    let Some((_, Plist::Array(objects))) = top.iter_mut().find(|(k, _)| k == "$objects") else {
        return Err("swc.db has no objects".into());
    };
    // A class object the archive already has, else a new one (`swcd` writes `NSObject` as each
    // class's superclass).
    let class = |name: &str, objects: &mut Vec<Plist>| {
        swc::class_object(json, name).unwrap_or_else(|| {
            objects.push(Plist::Dict(vec![
                ("$classes".into(), Plist::Array(vec![Plist::String(name.into()), Plist::String("NSObject".into())])),
                ("$classname".into(), Plist::String(name.into())),
            ]));
            objects.len() - 1
        })
    };
    let pattern_class = changes.iter().any(|c| c.patterns == Some(true)).then(|| class("_SWCPatternList", objects));
    let date_class = changes.iter().any(|c| c.checked.is_some()).then(|| class("NSDate", objects));
    for c in changes {
        let mut sets = vec![("fields", Plist::Integer(i128::from(c.fields)))];
        if let Some(all) = c.patterns {
            sets.push((
                "patternList",
                match (all, pattern_class) {
                    (true, Some(cls)) => {
                        objects.push(Plist::Data(pattern_data.clone()));
                        let data = objects.len() - 1;
                        objects.push(Plist::Dict(vec![("$class".into(), uid(cls)), ("patternData".into(), uid(data))]));
                        uid(objects.len() - 1)
                    }
                    _ => uid(0),
                },
            ));
        }
        if let (Some(t), Some(cls)) = (c.checked, date_class) {
            objects.push(Plist::Dict(vec![("$class".into(), uid(cls)), ("NS.time".into(), Plist::Real(t))]));
            sets.push(("lastCheckedDate", uid(objects.len() - 1)));
        }
        if c.clear_error {
            sets.push(("lastErrorJSON", uid(0)));
            sets.push(("retryCount", uid(0)));
        }
        let entry = objects.get_mut(c.object).ok_or_else(|| format!("swc.db has no object {}", c.object))?;
        for (k, v) in sets {
            put(entry, k, v)?;
        }
    }
    Ok(())
}

/// Reads `swc.db`: the archive and its JSON form.
fn read(path: &Path) -> Result<(Plist, Value), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("swc.db: {e}"))?;
    let archive = plist::decode(&bytes).map_err(|e| format!("swc.db: {e}"))?;
    let json = to_json(&archive);
    Ok((archive, json))
}

/// Every entry in the device's `swc.db` (`data`: its data directory).
pub(crate) fn entries(data: &Path) -> Result<Vec<swc::Entry>, String> {
    let (_, json) = read(&db_path(data)?)?;
    swc::entries(&json)
}

/// Writes `swc.db` whole: a file of its own beside it (unique per call), then renamed over it,
/// with the original's permissions.
fn write(path: &Path, archive: &Plist) -> Result<(), String> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let fail = |e: std::io::Error| format!("swc.db: {e}");
    let bytes = plist::encode(archive)?;
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("db.simee-tmp-{}-{n}", std::process::id()));
    let result = std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::metadata(path)?.permissions()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(fail)
}

/// Holds an exclusive lock on a file in simee's state directory until dropped: a change reads,
/// edits and rewrites the whole database, so two at once (threads, connections or processes) must
/// not interleave. The kernel drops it with the process. The file stays (one empty file per
/// device under `<state>/locks`): removing it after use would let a waiter lock the unlinked file
/// while a newcomer creates and locks a new one, and both would hold "the" lock. Nothing is left
/// in the device's data directory, which belongs to the simulator.
struct Locked(#[allow(dead_code, reason = "held for its lock, released on drop")] std::fs::File);

/// The lock file for the database at `db`, under `dir`: named by a stable hash of the path (FNV-1a,
/// so every simee build and process agrees on it).
fn lock_file(dir: &Path, db: &Path) -> PathBuf {
    let hash =
        db.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3));
    dir.join(format!("swc-{hash:016x}.lock"))
}

fn lock(path: &Path) -> Result<Locked, String> {
    let dir = crate::state_dir()
        .map(|d| d.join("locks"))
        .ok_or("locking swc.db: no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
    let lock = lock_file(&dir, path);
    let fail = |e: std::io::Error| format!("locking swc.db ({}): {e}", lock.display());
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).map_err(fail)?;
    file.lock().map_err(fail)?;
    Ok(Locked(file))
}

/// Carries out `call` on the device whose data directory is `data` and answers with the app's
/// links as they read afterwards, in Android's shape (`{links, commands}`). `declared` is the
/// app's associated domains (its entitlement). A change runs `stop` (stops `swcd`, which a booted
/// device restarts on demand) before reading and again after writing, and names it in `commands`.
pub(crate) fn links(
    data: &Path,
    call: &Call,
    declared: &[String],
    stop: &mut dyn FnMut() -> Result<Option<String>, String>,
) -> Result<Value, String> {
    let path = db_path(data)?;
    let mut commands = Vec::new();
    if !matches!(call.request, Request::Get) {
        let (_, json) = read(&path)?;
        // Checked before swcd is stopped: a refused change touches nothing.
        swc::plan(call, declared, &swc::entries(&json)?)?;
        commands.extend(stop()?);
        let _held = lock(&path)?;
        let (mut archive, json) = read(&path)?;
        let changes = swc::plan(call, declared, &swc::entries(&json)?)?;
        apply(&mut archive, &json, &changes)?;
        write(&path, &archive)?;
        drop(_held);
        commands.push(format!("swc.db: {} entr{} changed", changes.len(), if changes.len() == 1 { "y" } else { "ies" }));
        commands.extend(stop()?);
    } else {
        swc::plan(call, declared, &[])?;
    }
    let (_, json) = read(&path)?;
    let report = swc::report(&call.package, declared, &swc::entries(&json)?);
    commands.push("swc.db: read".into());
    Ok(json!({"links": report, "commands": commands}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The trimmed iOS 27.2 database sim-core's tests read, as the binary archive `swcd` writes.
    fn fixture(name: &str) -> Vec<u8> {
        let xml =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata/swc").join(name)).expect("fixture");
        xml_to_binary(&xml)
    }

    /// An XML archive as a binary one (the decoder reads only binary), through the same JSON form.
    fn xml_to_binary(xml: &str) -> Vec<u8> {
        fn from_json(v: &Value, key: Option<&str>) -> Plist {
            match v {
                Value::Object(m) if m.len() == 1 && m.contains_key("CF$UID") => uid(m["CF$UID"].as_u64().expect("uid") as usize),
                Value::Object(m) => Plist::Dict(m.iter().map(|(k, v)| (k.clone(), from_json(v, Some(k)))).collect()),
                Value::Array(a) => Plist::Array(a.iter().map(|v| from_json(v, None)).collect()),
                Value::Bool(b) => Plist::Bool(*b),
                Value::Number(n) if n.is_f64() || key == Some("NS.time") => Plist::Real(n.as_f64().expect("real")),
                Value::Number(n) => Plist::Integer(i128::from(n.as_i64().expect("int"))),
                // Only these keys hold data in an swc.db; every other string is text.
                Value::String(s) if matches!(key, Some("patternData" | "applicationPersistentIdentifier" | "lastErrorJSON")) => {
                    Plist::Data(base64::engine::general_purpose::STANDARD.decode(s).expect("base64"))
                }
                Value::String(s) => Plist::String(s.clone()),
                Value::Null => Plist::String("$null".into()),
            }
        }
        plist::encode(&from_json(&sim_core::plist::xml_to_json(xml).expect("xml"), None)).expect("encoded")
    }

    /// A device data directory holding `db` where `swcd` keeps it.
    fn device(name: &str, db: &[u8]) -> PathBuf {
        crate::isolate_for_tests();
        let data = std::env::temp_dir().join(format!("simee-swc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let dir = data.join("Containers/Data/InternalDaemon/EECDE79B/com.apple.SharedWebCredentials");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("swc.db"), db).expect("db");
        data
    }

    fn call(p: Value) -> Call {
        Call::parse(&p).expect("call")
    }

    #[test]
    fn set_writes_an_override_swcd_reads_back_and_reset_drops_it() {
        let data = device("set", &fixture("swc-unverified-ios27.2.xml"));
        let declared = vec!["applinks:example.test".to_owned()];
        let mut stops = 0;
        let mut stop = || -> Result<Option<String>, String> {
            stops += 1;
            Ok(Some("launchctl kill SIGKILL system/com.apple.swcd".into()))
        };
        let got =
            links(&data, &call(json!({"bundle_id": "dev.simee.research.links", "action": "get"})), &declared, &mut stop).expect("get");
        assert_eq!(got["links"]["domains"][0]["state"], "none");
        let set = json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": "example.test", "state": "verified"});
        let got = links(&data, &call(set), &declared, &mut stop).expect("set");
        let d = &got["links"]["domains"][0];
        assert_eq!((d["state"].as_str(), d["override"].as_bool(), d["error"].is_null()), (Some("verified"), Some(true), true), "{got}");
        assert_eq!(got["commands"][0], "launchctl kill SIGKILL system/com.apple.swcd");
        // What was written is a keyed archive swcd's own reader takes: every entry still reads,
        // and the new pattern list is the one-pattern list `swcd` writes for `paths: ["*"]`.
        let (_, json) = read(&db_path(&data).expect("db")).expect("read");
        let e = swc::entries(&json).expect("entries");
        let objects = json["$objects"].as_array().expect("objects");
        let entry = &objects[e[0].object];
        let list = &objects[entry["patternList"]["CF$UID"].as_u64().expect("list") as usize];
        let data_b64 = objects[list["patternData"]["CF$UID"].as_u64().expect("data") as usize].as_str().expect("b64");
        let inner = plist::decode(&base64::engine::general_purpose::STANDARD.decode(data_b64).expect("base64")).expect("inner");
        assert_eq!(inner, Plist::Array(vec![Plist::Data(swc::PATTERN_ALL.to_vec())]));
        let got =
            links(&data, &call(json!({"bundle_id": "dev.simee.research.links", "action": "reset"})), &declared, &mut stop).expect("reset");
        assert_eq!(
            (got["links"]["domains"][0]["state"].as_str(), got["links"]["domains"][0]["override"].as_bool()),
            (Some("none"), Some(false))
        );
        assert_eq!(stops, 4, "stopped before reading and after writing, for each change only");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn concurrent_changes_never_corrupt_or_lose_each_other() {
        // Half the threads set the user's approval, half the site's: two changes to one entry that
        // touch different bits, so both must survive any order. Without the lock a thread reads,
        // edits and writes over another's change, and one of the two is lost.
        let data = device("concurrent", &fixture("swc-unverified-ios27.2.xml"));
        let declared = vec!["applinks:example.test".to_owned()];
        let path = db_path(&data).expect("db");
        let (_, json) = read(&path).expect("read");
        let before = swc::entries(&json).expect("entries")[0].fields;
        assert_eq!(
            (swc::user_approval(before), swc::site_approval(before)),
            (swc::Approval::Unspecified, swc::Approval::Unspecified),
            "the fixture starts with neither"
        );
        let threads = 16;
        let start = std::sync::Barrier::new(threads);
        std::thread::scope(|scope| {
            for i in 0..threads {
                let (data, declared, start) = (&data, &declared, &start);
                scope.spawn(move || {
                    let state = if i % 2 == 0 { "selected" } else { "verified" };
                    let c =
                        call(json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": "example.test", "state": state}));
                    start.wait();
                    links(data, &c, declared, &mut || Ok(None)).expect("change");
                });
            }
        });
        // Every write was whole and none was lost: both approvals are there.
        let (_, json) = read(&path).expect("a whole archive");
        let fields = swc::entries(&json).expect("entries")[0].fields;
        assert_eq!(swc::user_approval(fields), swc::Approval::Approved, "a thread's selection was lost");
        assert_eq!(swc::site_approval(fields), swc::Approval::Approved, "a thread's verification was lost");
        let left: Vec<_> = std::fs::read_dir(path.parent().expect("dir"))
            .expect("dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "swc.db")
            .collect();
        assert!(left.is_empty(), "nothing else is left beside swc.db: {left:?}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_lock_lives_in_simees_state_not_the_devices_data() {
        let data = device("lockfile", &fixture("swc-unverified-ios27.2.xml"));
        let path = db_path(&data).expect("db");
        let _held = lock(&path).expect("lock");
        let state = crate::state_dir().expect("isolated state");
        let file = lock_file(&state.join("locks"), &path);
        assert!(file.is_file(), "{}", file.display());
        assert!(!path.parent().expect("dir").join("swc.db.simee-lock").exists());
        // One file per database: the name is stable, and another database gets another.
        assert_eq!(lock_file(&state, &path), lock_file(&state, &path));
        assert_ne!(lock_file(&state, &path), lock_file(&state, &path.with_extension("other")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_refused_change_never_stops_swcd_or_writes() {
        let db = fixture("swc-unverified-ios27.2.xml");
        let data = device("refused", &db);
        let mut stop = || -> Result<Option<String>, String> { panic!("stopped") };
        let set = json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": "other.test", "state": "verified"});
        let err = links(&data, &call(set), &["applinks:example.test".into()], &mut stop).expect_err("unclaimed");
        assert!(err.contains("doesn't claim other.test"), "{err}");
        assert_eq!(std::fs::read(db_path(&data).expect("db")).expect("db"), db, "untouched");
        let _ = std::fs::remove_dir_all(&data);
        assert!(db_path(Path::new("/nonexistent-simee")).is_err());
    }
}
