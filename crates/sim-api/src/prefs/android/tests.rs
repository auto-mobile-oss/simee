//! The Android backend against `sim_android`'s fake device (`files::fake`: the app's data dir in
//! a host directory, `run-as` only for a debuggable app), wrapped by a fake activity manager that
//! keeps which apps run (`pidof`, `am force-stop`, `am start`) and can end every data shell.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::Android;
use sim_android::files::fake::{FakeFiles, Root, fake_files_adb};
use sim_android::testing::{FakeEmulator, fake_emulator, write_script};
use sim_core::platform::Platform;

use super::super::{Change, PrefValue, Source, call, sink};
use super::{AndroidPrefs, Backend, Feed, Store, StoreKind, datastore, xml};

pub(in crate::prefs) const APP: &str = "com.example.app";
const DATA: &str = "data/user/0/com.example.app";

/// Answers `pidof`, `am force-stop`, the launcher query and `am start` from `procs` (one process
/// name a line: `<package>` or `<package>:<name>`), logging each `am` to `am.log`; everything else
/// goes to the files fake, whose data shells find `ps` and `cksum` in `fakebin` ([`FAKE_PS`],
/// [`FAKE_CKSUM`]).
const FAKE_AM: &str = r#"here=$(dirname "$0")
all="$*"; last=${all##* }
# A data shell: its input ends once `stop` is there, as a stopped device's shell does.
case "$*" in *"exec sh'")
  { while IFS= read -r line; do [ -e "$here/stop" ] && break; printf '%s\n' "$line"; done; } | "$here/adb-files" "$@"
  exit $?;;
esac
case "$*" in
*" shell pidof -s "*) grep -qx "$last" "$here/procs" && { echo 4242; exit 0; }; exit 1;;
*" shell am force-stop "*)
  echo "force-stop $last" >> "$here/am.log"
  grep -vx -e "$last" -e "$last:.*" "$here/procs" > "$here/procs.new"; mv "$here/procs.new" "$here/procs"; exit 0;;
*" shell cmd package query-activities "*) echo "$last/.MainActivity"; exit 0;;
*" shell am start "*)
  c=${last#\'}; c=${c%\'}; p=${c%%/*}
  echo "start $p" >> "$here/am.log"; echo "$p" >> "$here/procs"; echo "Status: ok"; exit 0;;
esac
exec "$here/adb-files" "$@"
"#;

/// toybox's `ps -A -o NAME`: a header, then `procs`; fails while `ps-fails` is there.
const FAKE_PS: &str = r#"here=$(dirname "$0")/..
[ -e "$here/ps-fails" ] && { echo "ps: bad -o" >&2; exit 1; }
echo NAME; cat "$here/procs"
"#;

/// The host's `cksum`, then, while `vanish` is there, the file it summed moved aside: a write
/// caught between the checksum and the read.
const FAKE_CKSUM: &str = r#"here=$(dirname "$0")/..
PATH=${PATH#*fakebin:} cksum "$@" || exit $?
if [ -e "$here/vanish" ]; then for f in "$@"; do PATH=${PATH#*fakebin:} mv "$f" "$f.aside"; done; fi
"#;

pub(in crate::prefs) struct Fixture {
    root: PathBuf,
    android: Android,
    fake: FakeFiles,
    tools: PathBuf,
    _emulator: FakeEmulator,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(in crate::prefs) fn fixture(tag: &str) -> Fixture {
    let root = PathBuf::from("/tmp").join(format!("sa-prefs-android-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let image = root.join("sdk/system-images/android-34/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-34;google_apis;arm64-v8a", None).expect("create");
    let fake = fake_files_adb(&android, Root::None);
    let tools = root.join("sdk/platform-tools");
    std::fs::rename(tools.join("adb"), tools.join("adb-files")).expect("move the files fake");
    write_script(&tools.join("adb"), FAKE_AM);
    write_script(&tools.join("fakebin/ps"), FAKE_PS);
    write_script(&tools.join("fakebin/cksum"), FAKE_CKSUM);
    std::fs::write(tools.join("procs"), "").expect("procs");
    let _emulator = fake_emulator(&android, "phone");
    Fixture { root, android, fake, tools, _emulator }
}

impl Fixture {
    pub(in crate::prefs) fn backend(&self) -> AndroidPrefs {
        AndroidPrefs::with(self.android.clone()).poll(Duration::from_millis(20))
    }

    pub(in crate::prefs) fn put(&self, rel: &str, bytes: &[u8]) {
        let path = self.fake.on_device(&format!("{DATA}/{rel}"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, bytes).expect("write");
    }

    fn get(&self, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(self.fake.on_device(&format!("{DATA}/{rel}"))).ok()
    }

    /// These processes run (and no others).
    fn run(&self, procs: &[&str]) {
        std::fs::write(self.tools.join("procs"), procs.iter().map(|p| format!("{p}\n")).collect::<String>()).expect("procs");
    }

    fn running(&self) -> String {
        std::fs::read_to_string(self.tools.join("procs")).unwrap_or_default()
    }

    /// Whether `name` (in the fake's tools dir) is there.
    fn mark(&self, name: &str, on: bool) {
        let path = self.tools.join(name);
        if on {
            std::fs::write(path, "").expect("mark");
        } else {
            let _ = std::fs::remove_file(path);
        }
    }

    fn am(&self) -> Vec<String> {
        std::fs::read_to_string(self.tools.join("am.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn api(&self, backend: &mut AndroidPrefs, method: &str, p: Value) -> Result<Value, String> {
        call(backend, Platform::Android, "phone", method, &p)
    }
}

pub(in crate::prefs) const SETTINGS: &str = "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>
<map>
    <string name=\"name\">Ada</string>
    <int name=\"launches\" value=\"3\" />
    <boolean name=\"onboarded\" value=\"false\" />
    <set name=\"tags\">
        <string>x</string>
    </set>
</map>
";

fn typed(ty: &str, value: Value) -> Value {
    json!({"type": ty, "value": value})
}

fn entries(pairs: &[(&str, PrefValue)]) -> super::Entries {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
}

#[test]
fn an_apps_stores_list_and_read_typed() {
    let f = fixture("read");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    f.put("shared_prefs/settings.xml.tmp", b"not a store");
    let ds =
        entries(&[("theme", PrefValue::String("dark".into())), ("scale", PrefValue::Double(1.25)), ("blob", PrefValue::Data(vec![1, 2]))]);
    f.put("files/datastore/user.preferences_pb", &datastore::write(&ds).expect("encode"));
    let mut b = f.backend();
    let stores = f.api(&mut b, "prefs_stores", json!({"bundle_id": APP})).expect("stores");
    let ids: Vec<&str> = stores.as_array().expect("array").iter().map(|s| s["id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["datastore/user.preferences_pb", "shared_prefs/a.xml", "shared_prefs/settings.xml"]);
    assert_eq!(stores[0]["kind"], "datastore");
    assert_eq!(stores[2]["kind"], "shared_preferences");

    let read = f.api(&mut b, "prefs_read", json!({"bundle_id": APP, "store": "shared_prefs/settings.xml"})).expect("read");
    let values = &read[0]["values"];
    assert_eq!(values["name"], typed("string", json!("Ada")));
    assert_eq!(values["launches"], typed("int", json!(3)));
    assert_eq!(values["onboarded"], typed("bool", json!(false)));
    assert_eq!(values["tags"], typed("string_set", json!(["x"])));
    let all = f.api(&mut b, "prefs_read", json!({"bundle_id": APP})).expect("every store");
    assert_eq!(all[0]["values"]["scale"], typed("double", json!(1.25)));
    assert_eq!(all[0]["values"]["blob"], typed("data", json!("AQI=")));
    assert_eq!(all[1]["values"], json!({}), "a.xml is an empty map");

    // One that doesn't parse answers its own error; the others still read.
    f.put("shared_prefs/broken.xml", b"<map><int name=\"n\" value=\"x\" /></map>");
    let all = f.api(&mut b, "prefs_read", json!({"bundle_id": APP})).expect("every store");
    let broken = all.as_array().expect("array").iter().find(|s| s["store"]["id"] == "shared_prefs/broken.xml").expect("broken");
    assert!(broken["error"].as_str().expect("error").starts_with("shared_prefs/broken.xml: `n`: `x` isn't a 32-bit integer"), "{broken}");

    let missing = f.api(&mut b, "prefs_read", json!({"bundle_id": APP, "store": "shared_prefs/nope.xml"})).expect_err("missing");
    assert_eq!(missing, "com.example.app has no store `shared_prefs/nope.xml` (prefs_stores lists its stores)");
    let release = f.api(&mut b, "prefs_stores", json!({"bundle_id": "com.example.release"})).expect_err("release");
    assert!(release.contains("isn't debuggable"), "{release}");
    let gone = f.api(&mut b, "prefs_stores", json!({"bundle_id": "com.example.gone"})).expect_err("not installed");
    assert!(gone.contains("isn't installed"), "{gone}");
    assert!(f.am().is_empty(), "reading never stops the app: {:?}", f.am());
}

// #1858: the preference methods take no `root` parameter, so their refusal doesn't offer one.
#[test]
fn a_release_app_without_root_is_refused_with_what_works_for_prefs() {
    let f = fixture("noroot");
    let mut b = f.backend();
    let read = f.api(&mut b, "prefs_read", json!({"bundle_id": "com.example.release"})).expect_err("no way in");
    assert!(read.starts_with("can't reach com.example.release's files: it isn't debuggable"), "{read}");
    assert!(read.contains("adbd isn't root and `su 0` isn't there"), "{read}");
    assert!(read.contains("debuggable build of the app (so `run-as` works)"), "{read}");
    assert!(read.contains("google_apis, not google_apis_playstore") && read.contains("adbd or `su 0` gives root"), "{read}");
    assert!(!read.contains("root: true") && !read.contains("adb root"), "names no parameter prefs lack: {read}");
}

#[test]
fn a_backup_is_what_the_app_loads() {
    let f = fixture("backup");
    // Android renamed the file aside for a write and was stopped before it finished.
    f.put("shared_prefs/settings.xml.bak", SETTINGS.as_bytes());
    f.put("shared_prefs/settings.xml", b"<map><string name=\"half");
    let mut b = f.backend();
    let store = Store::new(StoreKind::SharedPreferences, APP, "settings");
    assert_eq!(b.read("phone", &store).expect("read")["name"], PrefValue::String("Ada".into()));
    let done = f.api(
        &mut b,
        "prefs_write",
        json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "launches", "type": "int", "value": 4}),
    );
    assert_eq!(done.expect("write")["app"], "untouched");
    assert_eq!(f.get("shared_prefs/settings.xml.bak"), None, "a stale backup would undo the write when the app loads");
    let after = xml::parse(&f.get("shared_prefs/settings.xml").expect("file")).expect("parse");
    assert_eq!(after["launches"], PrefValue::Int(4));
    assert_eq!(after["name"], PrefValue::String("Ada".into()), "written over what the app would have loaded");
}

#[test]
fn a_write_to_an_app_that_isnt_running_leaves_it_alone() {
    let f = fixture("idle");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    let mut b = f.backend();
    let done = f
        .api(
            &mut b,
            "prefs_write",
            json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "name", "type": "string", "value": "Grace & <co>"}),
        )
        .expect("write");
    assert_eq!(done, json!({"store": "shared_prefs/settings.xml", "key": "name", "visible": "now", "app": "untouched"}));
    assert!(f.am().is_empty(), "{:?}", f.am());
    let after = xml::parse(&f.get("shared_prefs/settings.xml").expect("file")).expect("parse");
    assert_eq!(after["name"], PrefValue::String("Grace & <co>".into()));
    assert_eq!(after["launches"], PrefValue::Int(3), "the other keys are kept");
    // The write went through the files API's temp file and rename, as the app's own uid.
    assert!(f.fake.calls().iter().any(|c| c.starts_with("exec-in run-as com.example.app ")), "{:?}", f.fake.calls());

    // A new store is made; a new DataStore dir too.
    let batch = json!({"bundle_id": APP, "store": "datastore/user.preferences_pb", "ops": [
        {"key": "scale", "type": "double", "value": 2.5},
        {"key": "tags", "type": "string_set", "value": ["b", "a"]},
        {"key": "gone", "delete": true}]});
    let done = f.api(&mut b, "prefs_batch", batch).expect("batch");
    assert_eq!(done["keys"], json!(["scale", "tags", "gone"]));
    let ds = datastore::parse(&f.get("files/datastore/user.preferences_pb").expect("datastore")).expect("parse");
    assert_eq!(ds, entries(&[("scale", PrefValue::Double(2.5)), ("tags", PrefValue::StringSet(["a".to_owned(), "b".to_owned()].into()))]));
}

#[test]
fn a_write_to_a_running_app_stops_it_and_launches_it_again() {
    let f = fixture("running");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    f.run(&[APP]);
    let mut b = f.backend();
    let done =
        f.api(&mut b, "prefs_delete", json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "tags"})).expect("delete");
    assert_eq!(done["app"], "relaunched");
    assert_eq!(done["visible"], "now");
    assert!(done["note"].as_str().expect("note").contains("writes its in-memory copy back"), "{done}");
    assert_eq!(f.am(), ["force-stop com.example.app", "start com.example.app"], "stopped before the write, started after");
    assert_eq!(f.running().trim(), APP);
    assert!(!xml::parse(&f.get("shared_prefs/settings.xml").expect("file")).expect("parse").contains_key("tags"));

    // Without a relaunch it stays stopped, and says so.
    let mut b = f.backend().relaunch(false);
    let done = f
        .api(
            &mut b,
            "prefs_write",
            json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "launches", "type": "int", "value": 9}),
        )
        .expect("write");
    assert_eq!(done["app"], "stopped");
    assert!(done["note"].as_str().expect("note").contains("stays stopped"), "{done}");
    assert_eq!(f.running().trim(), "");
}

#[test]
fn a_write_that_changes_nothing_touches_nothing() {
    let f = fixture("noop");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    f.run(&[APP]);
    let before = f.fake.calls().len();
    let mut b = f.backend();
    for p in [
        json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "missing"}),
        json!({"bundle_id": APP, "store": "shared_prefs/never.xml", "key": "missing"}),
    ] {
        assert_eq!(f.api(&mut b, "prefs_delete", p).expect("delete")["app"], "untouched");
    }
    let same = json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "launches", "type": "int", "value": 3});
    assert_eq!(f.api(&mut b, "prefs_write", same).expect("same value")["app"], "untouched");
    assert!(f.am().is_empty(), "{:?}", f.am());
    assert_eq!(f.get("shared_prefs/never.xml"), None, "a delete makes no store");
    assert!(!f.fake.calls()[before..].iter().any(|c| c.starts_with("exec-in")), "nothing written");
}

/// The next change the feed sends, within a few seconds.
fn next(source: &Source) -> Change {
    source.rx.recv_timeout(Duration::from_secs(10)).expect("a change")
}

#[test]
fn the_feed_reports_what_the_app_writes() {
    let f = fixture("feed");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    let mut b = f.backend();
    let (tx, source) = sink();
    b.watch("phone", APP, None, tx).expect("watch");

    // The app's apply(): one key changed, one added.
    f.put(
        "shared_prefs/settings.xml",
        SETTINGS.replace("value=\"3\"", "value=\"4\"").replace("</map>", "    <long name=\"t\" value=\"7\" />\n</map>").as_bytes(),
    );
    let c = next(&source);
    assert_eq!((c.store.id().as_str(), c.key.as_str()), ("shared_prefs/settings.xml", "launches"));
    assert_eq!((c.old, c.new), (Some(PrefValue::Int(3)), Some(PrefValue::Int(4))));
    let c = next(&source);
    assert_eq!((c.key.as_str(), c.old, c.new), ("t", None, Some(PrefValue::Long(7))));

    // Mid-write: the file renamed aside to its backup, then a half-written one. Nothing changes
    // until the write finishes.
    let path = f.fake.on_device(&format!("{DATA}/shared_prefs/settings.xml"));
    std::fs::rename(&path, path.with_extension("xml.bak")).expect("backup");
    f.put("shared_prefs/settings.xml", b"<map><string name=\"na");
    std::thread::sleep(Duration::from_millis(200));
    assert!(source.rx.try_recv().is_err(), "a write in progress is no change");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    std::fs::remove_file(path.with_extension("xml.bak")).expect("done");
    let mut got: Vec<(String, Option<PrefValue>)> = (0..2).map(|_| next(&source)).map(|c| (c.key, c.new)).collect();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, [("launches".to_owned(), Some(PrefValue::Int(3))), ("t".to_owned(), None)]);

    // A new DataStore store, and a store removed.
    f.put("files/datastore/user.preferences_pb", &datastore::write(&entries(&[("on", PrefValue::Bool(true))])).expect("encode"));
    let c = next(&source);
    assert_eq!((c.store.id().as_str(), c.key.as_str(), c.new), ("datastore/user.preferences_pb", "on", Some(PrefValue::Bool(true))));
    std::fs::remove_file(f.fake.on_device(&format!("{DATA}/files/datastore/user.preferences_pb"))).expect("rm");
    let c = next(&source);
    assert_eq!((c.key.as_str(), c.old, c.new), ("on", Some(PrefValue::Bool(true)), None));

    // This API's own write is in the feed too.
    f.api(
        &mut b,
        "prefs_write",
        json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "onboarded", "type": "bool", "value": true}),
    )
    .expect("write");
    let c = next(&source);
    assert_eq!((c.key.as_str(), c.new), ("onboarded", Some(PrefValue::Bool(true))));
    // One data shell for the whole feed, and one for the write's read.
    let shells = f.fake.calls().iter().filter(|c| c.starts_with("shell run-as com.example.app sh -c ") && c.ends_with("exec sh'")).count();
    assert_eq!(shells, 2, "{:?}", f.fake.calls());
    drop(source);
}

#[test]
fn a_feed_of_one_store_reports_only_it_and_ends_with_the_device() {
    let f = fixture("feed-one");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    let mut b = f.backend();
    let (tx, source) = sink();
    let store = Store::new(StoreKind::SharedPreferences, APP, "settings");
    b.watch("phone", APP, Some(&store), tx).expect("watch");
    f.put("shared_prefs/a.xml", b"<map><int name=\"other\" value=\"1\" /></map>");
    f.put("shared_prefs/settings.xml", SETTINGS.replace("Ada", "Lin").as_bytes());
    let c = next(&source);
    assert_eq!((c.store, c.key.as_str()), (store, "name"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(source.rx.try_recv().is_err(), "a.xml isn't this feed's");

    // The device goes away: its shell ends and can't be opened again, so the feed ends.
    write_script(&f.tools.join("adb"), "exit 1\n");
    std::fs::write(f.tools.join("stop"), "").expect("stop");
    let ended = source.rx.recv_timeout(Duration::from_secs(10));
    assert_eq!(ended.err(), Some(std::sync::mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn a_write_stops_the_apps_background_processes_too() {
    let f = fixture("secondary");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    // Only its sync service runs, holding the preferences it loaded.
    f.run(&["com.example.app:sync", "com.example.application"]);
    let mut b = f.backend();
    let done = f
        .api(
            &mut b,
            "prefs_write",
            json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "launches", "type": "int", "value": 5}),
        )
        .expect("write");
    assert_eq!(done["app"], "stopped", "{done}");
    assert!(done["note"].as_str().expect("note").contains("its background process (com.example.app:sync) was running"), "{done}");
    assert_eq!(f.am(), ["force-stop com.example.app"], "stopped, and not launched: its main process wasn't running");
    assert_eq!(f.running(), "com.example.application\n", "another package's process is left alone");

    // The main process and a service: both stopped, the app launched again.
    f.run(&[APP, "com.example.app:sync"]);
    let done =
        f.api(&mut b, "prefs_delete", json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "tags"})).expect("delete");
    assert_eq!(done["app"], "relaunched", "{done}");
    assert_eq!(f.running().trim(), APP);

    // No process list: stopped whatever runs.
    f.run(&[]);
    f.mark("ps-fails", true);
    let done =
        f.api(&mut b, "prefs_delete", json!({"bundle_id": APP, "store": "shared_prefs/settings.xml", "key": "name"})).expect("delete");
    assert_eq!(done["app"], "stopped", "{done}");
    assert!(done["note"].as_str().expect("note").contains("couldn't be listed"), "{done}");
    assert_eq!(f.am().last().map(String::as_str), Some("force-stop com.example.app"));
    assert!(!xml::parse(&f.get("shared_prefs/settings.xml").expect("file")).expect("parse").contains_key("name"));
}

/// Every change one poll of `feed` sends.
fn tick(feed: &mut Feed) -> Vec<Change> {
    let (tx, source) = sink();
    assert!(feed.tick(&tx).expect("tick"), "the feed goes on");
    drop(tx);
    source.rx.try_iter().collect()
}

#[test]
fn a_store_one_poll_misses_isnt_removed_until_the_next_misses_it_too() {
    let f = fixture("missing");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    let mut b = f.backend();
    let mut feed = Feed::start(b.adb("phone").expect("adb"), APP, None, Duration::from_millis(20)).expect("feed");
    let path = f.fake.on_device(&format!("{DATA}/shared_prefs/settings.xml"));
    let aside = path.with_extension("aside");

    // A write caught between its rename and its new file: neither is there for one poll.
    std::fs::rename(&path, &aside).expect("aside");
    assert_eq!(tick(&mut feed), [], "one poll without the store is no removal");
    std::fs::rename(&aside, &path).expect("back");
    assert_eq!(tick(&mut feed), [], "it came back as it was");

    // Gone for two polls: removed, every key once.
    std::fs::remove_file(&path).expect("rm");
    assert_eq!(tick(&mut feed), []);
    let mut gone: Vec<(String, Option<PrefValue>)> = tick(&mut feed).into_iter().map(|c| (c.key, c.new)).collect();
    gone.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(gone.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["launches", "name", "onboarded", "tags"]);
    assert!(gone.iter().all(|(_, new)| new.is_none()), "{gone:?}");
    assert_eq!(tick(&mut feed), [], "reported once");
}

#[test]
fn a_store_that_goes_between_its_checksum_and_its_read_is_no_removal() {
    let f = fixture("vanish");
    f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
    let mut b = f.backend();
    let mut feed = Feed::start(b.adb("phone").expect("adb"), APP, None, Duration::from_millis(20)).expect("feed");
    let changed = SETTINGS.replace("value=\"3\"", "value=\"4\"");
    f.put("shared_prefs/settings.xml", changed.as_bytes());

    // The poll sums the new file, then the app's next write renames it away before the read.
    f.mark("vanish", true);
    assert_eq!(tick(&mut feed), [], "a store that went mid-write isn't every key removed");
    f.mark("vanish", false);
    let path = f.fake.on_device(&format!("{DATA}/shared_prefs/settings.xml"));
    std::fs::rename(path.with_extension("xml.aside"), &path).expect("back");
    let got: Vec<(String, Option<PrefValue>, Option<PrefValue>)> = tick(&mut feed).into_iter().map(|c| (c.key, c.old, c.new)).collect();
    assert_eq!(got, [("launches".to_owned(), Some(PrefValue::Int(3)), Some(PrefValue::Int(4)))]);
}
