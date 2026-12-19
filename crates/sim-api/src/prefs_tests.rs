use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;

use crate::methods::{self, METHODS, call as api};
use crate::prefs::fake::{Fake, unique};
use crate::prefs::*;

/// A session with one Android device, `pixel` (an AVD, not running: the fake backend needs none),
/// whose preferences are `fake`'s; `app` is unique to the test (feeds are per process).
fn session(tag: &str) -> (methods::Session, Fake, String, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("sim-api-prefs-{}", unique(tag)));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let app = unique("com.example.app");
    let fake = Fake::default()
        .with_store(
            Store::new(StoreKind::SharedPreferences, &app, &format!("{app}_preferences")),
            [("name".to_owned(), PrefValue::String("Ada".into())), ("launches".to_owned(), PrefValue::Int(3))].into(),
        )
        .with_store(
            Store::new(StoreKind::DataStore, &app, "settings"),
            [("tags".to_owned(), PrefValue::StringSet(["a".to_owned()].into()))].into(),
        );
    let mut s = methods::Session::with_android(android);
    s.prefs.android = Box::new(fake.clone());
    (s, fake, app, root)
}

fn ok(s: &mut methods::Session, method: &str, p: Value) -> Value {
    api(s, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
}

/// `base` with `extra`'s fields added.
fn with(base: Value, extra: Value) -> Value {
    let mut p = base;
    if let (Some(p), Some(extra)) = (p.as_object_mut(), extra.as_object()) {
        p.extend(extra.clone());
    }
    p
}

/// Follows `prefs_watch` from `cursor` until `n` changes have come (or 5 s pass), as a client
/// does: the feed's thread takes them as the backend sends them, so one call may see fewer.
fn follow(s: &mut methods::Session, params: &Value, cursor: &str, n: usize) -> (Vec<Value>, Value) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    let mut last = json!({"cursor": cursor});
    while events.len() < n && Instant::now() < deadline && last.get("ended").is_none() {
        last = ok(s, "prefs_watch", with(params.clone(), json!({"cursor": last["cursor"], "wait_ms": 1000})));
        events.extend(last["events"].as_array().cloned().unwrap_or_default());
    }
    (events, last)
}

#[test]
fn help_lists_every_prefs_method_on_both_platforms() {
    let help = ok(&mut methods::Session::default(), "help", Value::Null);
    for m in crate::prefs::METHODS {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *m)).unwrap_or_else(|| panic!("{m} in help"));
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{m}");
        assert!(METHODS.iter().any(|(name, ..)| name == m));
    }
}

#[test]
fn a_store_refuses_types_it_cannot_hold() {
    let shared = StoreKind::SharedPreferences;
    assert!(shared.check(&PrefValue::Float(1.0), "value").is_ok());
    assert_eq!(
        shared.check(&PrefValue::Double(1.0), "value").expect_err("double"),
        "`value` is a `double`, which Android SharedPreferences can't hold (it holds string, int, long, float, bool, string_set)"
    );
    assert!(shared.check(&PrefValue::Data(vec![1]), "value").is_err());
    assert!(StoreKind::DataStore.check(&PrefValue::Double(1.0), "value").is_ok());
    // DataStore 1.1's `bytes` (byteArrayPreferencesKey).
    assert!(StoreKind::DataStore.check(&PrefValue::Data(vec![1, 2]), "value").is_ok());
    assert!(StoreKind::DataStore.check(&PrefValue::Date(Date::from_unix(0, 0)), "value").is_err());
    assert!(StoreKind::AppDomain.check(&PrefValue::StringSet(Default::default()), "value").is_err());
    // Nested values are checked too: an iOS array can't hold an Android string set.
    let nested = PrefValue::Array(vec![PrefValue::Int(1), PrefValue::StringSet(Default::default())]);
    assert!(StoreKind::AppGroup.check(&nested, "value").expect_err("nested").contains("`string_set`"));
    assert!(StoreKind::Domain.check(&PrefValue::Array(vec![PrefValue::Data(vec![1])]), "value").is_ok());
    // No store holds an unsupported value: it's only read.
    let unsupported = PrefValue::Unsupported { native: "null".into(), raw: String::new() };
    assert!(StoreKind::Domain.check(&unsupported, "value").is_err() && StoreKind::SharedPreferences.check(&unsupported, "value").is_err());
}

#[test]
fn stores_and_reads_come_back_typed() {
    let (mut s, _fake, app, root) = session("read");
    let stores = ok(&mut s, "prefs_stores", json!({"device": "pixel", "bundle_id": app}));
    let ids: Vec<&str> = stores.as_array().expect("array").iter().filter_map(|st| st["id"].as_str()).collect();
    let shared_id = format!("shared_prefs/{app}_preferences.xml");
    assert_eq!(ids, [shared_id.as_str(), "datastore/settings.preferences_pb"]);

    let all = ok(&mut s, "prefs_read", json!({"device": "pixel", "bundle_id": app}));
    assert_eq!(all.as_array().map(Vec::len), Some(2));
    assert_eq!(
        all[0]["values"],
        json!({"launches": {"type": "int", "value": 3}, "name": {"type": "string", "value": "Ada"}}),
        "every key with its type"
    );
    assert_eq!(all[1]["values"]["tags"], json!({"type": "string_set", "value": ["a"]}));
    let one = ok(&mut s, "prefs_read", json!({"device": "pixel", "bundle_id": app, "store": "datastore/settings.preferences_pb"}));
    assert_eq!((one.as_array().map(Vec::len), one[0]["store"]["kind"].clone()), (Some(1), json!("datastore")));
    let err = api(&mut s, "prefs_read", &json!({"device": "pixel", "bundle_id": app, "store": 3})).expect_err("not a string");
    assert_eq!(err, "`store` must be a string, not 3");
    let err = api(&mut s, "prefs_read", &json!({"device": "pixel"})).expect_err("no app");
    assert!(err.starts_with("missing string parameter `bundle_id` (on Android, `bundle_id` is the package name"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn android_prefs_take_package_as_bundle_ids_alias() {
    let (mut s, _fake, app, root) = session("package");
    // The schema advertises `package` on every prefs method; it reaches the app as `bundle_id` does (#802).
    let by_package = ok(&mut s, "prefs_read", json!({"device": "pixel", "package": app}));
    assert_eq!(by_package, ok(&mut s, "prefs_read", json!({"device": "pixel", "bundle_id": app})));
    let stores = ok(&mut s, "prefs_stores", json!({"device": "pixel", "package": app}));
    assert_eq!(stores.as_array().map(Vec::len), Some(2));
    let both = json!({"device": "pixel", "package": app, "bundle_id": app});
    assert_eq!(api(&mut s, "prefs_read", &both).expect_err("both"), "give `bundle_id` or `package` (its Android alias), not both");
    let err = api(&mut s, "prefs_read", &json!({"device": "pixel", "app": app})).expect_err("app isn't a parameter");
    assert!(err.starts_with("missing string parameter `bundle_id` (") && err.ends_with("; `app` isn't a parameter here)"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn one_unreadable_store_or_unsupported_value_hides_nothing_else() {
    let (mut s, fake, app, root) = session("partial");
    let shared = Store::new(StoreKind::SharedPreferences, &app, &format!("{app}_preferences"));
    // Elements SharedPreferences' own API never writes, as another tool might leave them.
    let odd = Store::new(StoreKind::SharedPreferences, &app, "odd");
    let fake = fake.with_store(
        odd.clone(),
        [
            ("ratio".to_owned(), PrefValue::Unsupported { native: "double".into(), raw: "1.5".into() }),
            ("nothing".to_owned(), PrefValue::Unsupported { native: "null".into(), raw: String::new() }),
            ("fine".to_owned(), PrefValue::Bool(true)),
        ]
        .into(),
    );
    fake.unreadable(&shared);
    let all = ok(&mut s, "prefs_read", json!({"device": "pixel", "bundle_id": app}));
    let rows = all.as_array().expect("array");
    assert_eq!(rows.len(), 3, "every store answers");
    assert_eq!(rows[0]["error"], format!("the fake can't read `shared_prefs/{app}_preferences.xml`"));
    assert_eq!(rows[0].get("values"), None);
    assert_eq!(rows[1]["values"]["tags"]["type"], "string_set", "the next store still reads");
    assert_eq!(rows[2]["values"]["ratio"], json!({"type": "unsupported", "value": {"native": "double", "raw": "1.5"}}));
    assert_eq!(rows[2]["values"]["nothing"], json!({"type": "unsupported", "value": {"native": "null", "raw": ""}}));
    assert_eq!(rows[2]["values"]["fine"], json!({"type": "bool", "value": true}));
    // Naming the unreadable store fails the call, with the same error.
    let err = api(&mut s, "prefs_read", &json!({"device": "pixel", "bundle_id": app, "store": shared.id()})).expect_err("one");
    assert!(err.starts_with("the fake can't read"), "{err}");
    // An unsupported value is never written back.
    let p = json!({"device": "pixel", "bundle_id": app, "store": odd.id(), "key": "ratio", "type": "unsupported", "value": {"native": "double", "raw": "2"}});
    assert!(api(&mut s, "prefs_write", &p).expect_err("read-only").starts_with("`unsupported` values are read-only"));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn writes_are_typed_and_checked_before_the_backend_sees_them() {
    let (mut s, fake, app, root) = session("write");
    let store_id = format!("shared_prefs/{app}_preferences.xml");
    let store = Store::parse(Platform::Android, &app, &store_id).expect("store");
    let write = |s: &mut methods::Session, key: &str, ty: &str, value: Value| {
        api(s, "prefs_write", &json!({"device": "pixel", "bundle_id": app, "store": store_id, "key": key, "type": ty, "value": value}))
    };
    assert_eq!(
        write(&mut s, "launches", "long", json!(4_000_000_000_i64)),
        Ok(json!({"store": store_id, "key": "launches", "visible": "now", "app": "untouched"}))
    );
    assert_eq!(fake.entries(&store).expect("store")["launches"], PrefValue::Long(4_000_000_000));
    write(&mut s, "ratio", "float", json!(0.25)).expect("float");
    write(&mut s, "seen", "string_set", json!(["b", "a"])).expect("set");

    let before = fake.entries(&store);
    let refused = [
        ("int", json!(1.5), "`value` must be a whole number"),
        ("int", json!("3"), "`value` must be a whole number"),
        ("bool", json!(1), "`value` must be true or false"),
        ("double", json!(1.5), "which Android SharedPreferences can't hold"),
        ("date", json!("2026-11-27T10:00:00Z"), "which Android SharedPreferences can't hold"),
        ("data", json!("AAEC"), "which Android SharedPreferences can't hold"),
        ("dictionary", json!({}), "which Android SharedPreferences can't hold"),
        ("number", json!(1), "unknown type `number`"),
    ];
    for (ty, value, want) in refused {
        let err = write(&mut s, "k", ty, value.clone()).expect_err(ty);
        assert!(err.contains(want), "{ty} {value}: {err}");
    }
    assert_eq!(fake.entries(&store), before, "nothing refused reached the store");
    let err = api(&mut s, "prefs_write", &json!({"device": "pixel", "bundle_id": app, "store": store_id, "key": "k", "type": "int"}));
    assert_eq!(err.expect_err("no value"), "missing parameter `value`");

    // A running Android app would write its old values back: the backend stops it, writes, and
    // relaunches it, and says so.
    fake.reports(WriteResult {
        visible: Visibility::Now,
        app: AppState::Relaunched,
        note: Some("the app was running: stopped, written, relaunched".into()),
    });
    let done = write(&mut s, "name", "string", json!("Grace")).expect("write");
    assert_eq!(
        (done["visible"].clone(), done["app"].clone(), done["note"].clone()),
        (json!("now"), json!("relaunched"), json!("the app was running: stopped, written, relaunched"))
    );
    fake.reports(WriteResult { visible: Visibility::Now, app: AppState::Stopped, note: None });
    assert_eq!(write(&mut s, "name", "string", json!("Ada")).expect("write")["app"], "stopped");

    let gone = ok(&mut s, "prefs_delete", json!({"device": "pixel", "bundle_id": app, "store": store_id, "key": "name"}));
    assert_eq!((gone["key"].clone(), gone["app"].clone()), (json!("name"), json!("stopped")));
    assert!(!fake.entries(&store).expect("store").contains_key("name"));
    // DataStore holds bytes.
    let p = json!({"device": "pixel", "bundle_id": app, "store": "datastore/settings.preferences_pb", "key": "blob", "type": "data", "value": "AAEC"});
    ok(&mut s, "prefs_write", p);
    let ds = Store::parse(Platform::Android, &app, "datastore/settings.preferences_pb").expect("store");
    assert_eq!(fake.entries(&ds).expect("store")["blob"], PrefValue::Data(vec![0, 1, 2]));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_batch_is_all_or_nothing() {
    let (mut s, fake, app, root) = session("batch");
    let store_id = "datastore/settings.preferences_pb";
    let store = Store::parse(Platform::Android, &app, store_id).expect("store");
    let batch = |s: &mut methods::Session, ops: Value| {
        api(s, "prefs_batch", &json!({"device": "pixel", "bundle_id": app, "store": store_id, "ops": ops}))
    };
    let done = batch(
        &mut s,
        json!([{"key": "volume", "type": "double", "value": 0.5}, {"key": "tags", "delete": true}, {"key": "count", "type": "int", "value": 7}]),
    )
    .expect("batch");
    assert_eq!(done, json!({"store": store_id, "keys": ["volume", "tags", "count"], "visible": "now", "app": "untouched"}));
    let after = fake.entries(&store).expect("store");
    assert_eq!(after, [("count".to_owned(), PrefValue::Int(7)), ("volume".to_owned(), PrefValue::Double(0.5))].into());

    // One bad op refuses the whole batch before anything is written.
    let refused = [
        (
            json!([{"key": "a", "type": "int", "value": 1}, {"key": "b", "type": "int", "value": "x"}]),
            "`ops[1].value` must be a whole number",
        ),
        (json!([{"key": "a", "type": "int", "value": 1}, {"key": "a", "delete": true}]), "`ops` names `a` twice"),
        (json!([{"key": "a", "type": "date", "value": "2026-11-27T10:00:00Z"}]), "can't hold"),
        (json!([{"key": "a", "delete": true, "value": 1}]), "takes no `type` or `value`"),
        (json!([{"key": "a", "type": "int"}]), "give a string `type` and a `value`"),
        (json!([{"type": "int", "value": 1}]), "`ops[0]` has no string `key`"),
        (json!([{"key": "a", "delete": "yes"}]), "`ops[0].delete` must be true or false"),
        (json!([{"key": "a", "type": "int", "value": 1, "extra": 1}]), "`ops[0]` has `extra`"),
        (json!([{"key": "a", "type": "unsupported", "value": {}}]), "read-only"),
        (json!(["a"]), "`ops[0]` must be"),
        (json!([]), "`ops` is empty"),
        (json!({"key": "a"}), "`ops` must be an array"),
    ];
    for (ops, want) in refused {
        let err = batch(&mut s, ops.clone()).expect_err(&ops.to_string());
        assert!(err.contains(want), "{ops}: {err}");
        assert_eq!(fake.entries(&store).as_ref(), Some(&after), "{ops} wrote something");
    }
    // A backend failing part-way changes nothing either.
    fake.fail_on("b");
    let err = batch(&mut s, json!([{"key": "a", "type": "int", "value": 1}, {"key": "b", "type": "int", "value": 2}])).expect_err("fails");
    assert_eq!(err, "the fake failed writing `b`");
    assert_eq!(fake.entries(&store), Some(after));
    let err = api(&mut s, "prefs_batch", &json!({"device": "pixel", "bundle_id": app, "store": store_id})).expect_err("no ops");
    assert_eq!(err, "missing array parameter `ops`");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_watch_feed_reports_changes_in_order_with_old_and_new() {
    let (mut s, fake, app, root) = session("watch");
    let store_id = format!("shared_prefs/{app}_preferences.xml");
    let all = json!({"device": "pixel", "bundle_id": app});
    let first = ok(&mut s, "prefs_watch", all.clone());
    assert_eq!(first["events"], json!([]), "the first call is the baseline");
    let cursor = first["cursor"].as_str().expect("cursor").to_owned();
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": cursor})))["events"], json!([]), "nothing changed");

    let set = |s: &mut methods::Session, store: &str, key: &str, ty: &str, value: Value| {
        ok(s, "prefs_write", json!({"device": "pixel", "bundle_id": app, "store": store, "key": key, "type": ty, "value": value}));
    };
    set(&mut s, &store_id, "launches", "int", json!(4));
    set(&mut s, &store_id, "fresh", "bool", json!(true));
    set(&mut s, &store_id, "launches", "int", json!(4));
    ok(&mut s, "prefs_delete", json!({"device": "pixel", "bundle_id": app, "store": store_id, "key": "name"}));
    set(&mut s, "datastore/settings.preferences_pb", "x", "long", json!(1));

    let (events, last) = follow(&mut s, &all, &cursor, 4);
    let rows: Vec<(String, String, Value, Value)> = events
        .iter()
        .map(|e| {
            (e["store"].as_str().unwrap_or("").to_owned(), e["key"].as_str().unwrap_or("").to_owned(), e["old"].clone(), e["new"].clone())
        })
        .collect();
    let int = |n: i64| json!({"type": "int", "value": n});
    assert_eq!(
        rows,
        [
            (store_id.clone(), "launches".to_owned(), int(3), int(4)),
            (store_id.clone(), "fresh".to_owned(), Value::Null, json!({"type": "bool", "value": true})),
            (store_id.clone(), "name".to_owned(), json!({"type": "string", "value": "Ada"}), Value::Null),
            ("datastore/settings.preferences_pb".to_owned(), "x".to_owned(), Value::Null, json!({"type": "long", "value": 1})),
        ],
        "in order, an unchanged write reports nothing, every store of the app"
    );
    let ats: Vec<&str> = events.iter().filter_map(|e| e["at"].as_str()).collect();
    assert_eq!(ats[0], "2027-01-15T08:00:00Z", "ISO 8601");
    assert!(ats.windows(2).all(|w| Date::parse_iso8601(w[0]).ok() < Date::parse_iso8601(w[1]).ok()));
    let next = last["cursor"].as_str().expect("cursor").to_owned();
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": next})))["events"], json!([]), "read once, past the cursor");
    // An old cursor reads the same changes again (while the feed keeps them).
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": cursor})))["events"].as_array().map(Vec::len), Some(4));

    // One store's feed is its own, and sees only that store.
    let ds = with(all.clone(), json!({"store": "datastore/settings.preferences_pb"}));
    let one = ok(&mut s, "prefs_watch", ds.clone());
    set(&mut s, &store_id, "launches", "int", json!(5));
    set(&mut s, "datastore/settings.preferences_pb", "x", "long", json!(2));
    let (only, _) = follow(&mut s, &ds, one["cursor"].as_str().expect("cursor"), 1);
    assert_eq!(only.iter().map(|e| e["key"].clone()).collect::<Vec<_>>(), [json!("x")]);

    // A cursor that isn't this feed's starts over.
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": "999999:1"})))["reset"], true);
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": format!("{next}9")})))["reset"], true, "past the head");
    let err = api(&mut s, "prefs_watch", &with(all.clone(), json!({"wait_ms": -1}))).expect_err("wait");
    assert!(err.starts_with("`wait_ms` must be a whole number"), "{err}");

    // The device stopping closes the feed: what was sent is still read, then `ended`; a call
    // without a cursor starts a new feed.
    // The feed's thread takes changes as the backend sends them, so a fresh cursor can sit before
    // writes already made: follow to the head (the `launches` and `x` writes above) first.
    let (caught_up, head) = follow(&mut s, &all, &next, 2);
    assert_eq!(caught_up.len(), 2, "the writes since `next`");
    let before = head["cursor"].as_str().expect("cursor").to_owned();
    set(&mut s, &store_id, "launches", "int", json!(6));
    fake.close_feeds();
    let (late, ended) = follow(&mut s, &all, &before, 2);
    assert_eq!((late.len(), ended["ended"].clone()), (1, json!(true)), "{ended}");
    let again = ok(&mut s, "prefs_watch", all.clone());
    assert_eq!(again.get("ended"), None, "a new feed");
    assert_ne!(again["cursor"].as_str().and_then(|c| c.split(':').next()), before.split(':').next());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_watch_waits_for_the_next_change() {
    let (mut s, fake, app, root) = session("wait");
    let store = Store::parse(Platform::Android, &app, "datastore/settings.preferences_pb").expect("store");
    let cursor = ok(&mut s, "prefs_watch", json!({"device": "pixel", "bundle_id": app}))["cursor"].clone();
    let start = Instant::now();
    let quiet = ok(&mut s, "prefs_watch", json!({"device": "pixel", "bundle_id": app, "cursor": cursor, "wait_ms": 50}));
    assert_eq!(quiet["events"], json!([]));
    assert!(start.elapsed() >= Duration::from_millis(50), "{:?}", start.elapsed());
    // Another tool (the app) writes while the call waits.
    let mut other = fake.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        other.write("pixel", &store, "late", &PrefValue::Bool(true)).expect("write");
    });
    let start = Instant::now();
    let woke = ok(&mut s, "prefs_watch", json!({"device": "pixel", "bundle_id": app, "cursor": quiet["cursor"], "wait_ms": 10_000}));
    writer.join().expect("writer");
    assert_eq!(woke["events"][0]["key"], "late");
    assert!(start.elapsed() < Duration::from_secs(5), "answered when the change came: {:?}", start.elapsed());
    std::fs::remove_dir_all(root).ok();
}

/// `stop: true` ends the cursor's feed at once (its backend stops sending), answers `ended`,
/// starts nothing, and a stale cursor never stops the newer feed.
#[test]
fn a_stopped_feed_ends_now_and_its_backend_stops_sending() {
    let (mut s, fake, app, root) = session("stop");
    let all = json!({"device": "pixel", "bundle_id": app});
    let first = ok(&mut s, "prefs_watch", all.clone())["cursor"].as_str().expect("cursor").to_owned();
    assert_eq!(fake.watchers(), 1);
    let stopped = ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": first, "stop": true})));
    assert_eq!((stopped["ended"].clone(), stopped["events"].clone()), (json!(true), json!([])));
    let store = Store::new(StoreKind::SharedPreferences, &app, &format!("{app}_preferences"));
    let mut backend = fake.clone();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut n = 0;
    while fake.watchers() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        n += 1;
        backend.write("pixel", &store, "launches", &PrefValue::Int(n)).expect("write");
    }
    assert_eq!(fake.watchers(), 0, "the backend stopped sending, well before the idle stop");
    // A new feed starts; the old cursor can't stop it.
    let second = ok(&mut s, "prefs_watch", all.clone())["cursor"].as_str().expect("cursor").to_owned();
    assert_ne!(second.split(':').next(), first.split(':').next());
    ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": first, "stop": true})));
    assert_eq!(ok(&mut s, "prefs_watch", with(all.clone(), json!({"cursor": second})))["ended"], Value::Null, "still running");
    let err = api(&mut s, "prefs_watch", &with(all.clone(), json!({"stop": true}))).expect_err("no cursor");
    assert!(err.contains("`stop` needs the `cursor`"), "{err}");
    ok(&mut s, "prefs_watch", with(all, json!({"cursor": second, "stop": true})));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn parameters_are_checked_before_a_backend_runs() {
    let (mut s, _fake, app, root) = session("unavailable");
    s.prefs = Session::default();
    // A bad parameter is reported as that, before the Android backend asks the device anything.
    let err =
        api(&mut s, "prefs_write", &json!({"device": "pixel", "bundle_id": app, "store": "x", "key": "k", "type": "int", "value": 1}));
    assert!(err.expect_err("bad store").starts_with("`x` isn't an Android preferences store"));
    let mut ios = Unavailable(Platform::Ios);
    let err = call(&mut ios, Platform::Ios, "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000", "prefs_read", &json!({"bundle_id": "com.example"}));
    assert_eq!(err.expect_err("ios"), "app preferences (`prefs_*`) are not yet available on iOS devices");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn defaults_read_and_write_work_as_before_with_a_deprecation_warning() {
    let row = |m: &str| METHODS.iter().find(|(name, ..)| *name == m).copied().unwrap_or_else(|| panic!("{m}"));
    // The same parameters (and the device set every iOS method takes, #409); the description says it's going (#177).
    assert_eq!(
        row("defaults_read"),
        ("defaults_read", "device, domain, set?", "Deprecated, removed next release: use `prefs_read`. Read a preferences domain")
    );
    assert_eq!(
        row("defaults_write"),
        (
            "defaults_write",
            "device, domain, key, value, type?, set?",
            "Deprecated, removed next release: for an app's own defaults use `prefs_write` (`store` is this `domain`, plus `bundle_id` and a required `type`); it writes inside that app's container, so it doesn't reach the device-wide domains (`NSGlobalDomain`, `com.apple.*`) this does. Write a preference (type: string|int|float|bool)"
        )
    );
    for (m, new) in [("defaults_read", "prefs_read"), ("defaults_write", "prefs_write")] {
        let warning = crate::deprecation(m).expect("deprecated");
        assert!(warning.contains("deprecated") && warning.contains(new), "{warning}");
    }
    // The pointer says how the arguments map: `prefs_write` names the domain as `store`, not `domain`.
    let pointer = crate::deprecation("defaults_write").expect("deprecated");
    assert!(pointer.contains("`store`") && pointer.contains("`domain`") && pointer.contains("`type`"), "{pointer}");
    // `prefs_write` writes in one app's container, so the pointer says it isn't the device-wide domains' replacement.
    assert!(pointer.contains("app's own") && pointer.contains("device-wide") && pointer.contains("NSGlobalDomain"), "{pointer}");
    assert_eq!(crate::deprecation("prefs_read"), None);
    // The wire reply carries it beside the result, and only for these methods.
    let mut out = Vec::new();
    let mut wire = methods::Session::default();
    crate::handle_line_into(&mut wire, r#"{"id":1,"method":"defaults_read","params":{}}"#, &mut out);
    let reply: serde_json::Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(reply["warning"], crate::deprecation("defaults_read").expect("warning"));
    out.clear();
    crate::handle_line_into(&mut wire, r#"{"id":2,"method":"help","params":{}}"#, &mut out);
    assert!(serde_json::from_slice::<serde_json::Value>(&out).expect("json").get("warning").is_none());
    for m in ["defaults_read", "defaults_write"] {
        assert_eq!(methods::platforms(m), [Platform::Ios], "{m}");
    }
    assert_eq!(crate::input_schema("defaults_read").expect("schema")["required"], json!(["device", "domain"]));
    let write = crate::input_schema("defaults_write").expect("schema");
    assert_eq!(write["required"], json!(["device", "domain", "key", "value"]));
    assert_eq!(write["properties"]["type"], json!({"type": "string"}));
    // Still the iOS backend's: on an Android device, refused as before, not by the prefs methods.
    let (mut s, _fake, _app, root) = session("defaults");
    let err = api(&mut s, "defaults_read", &json!({"device": "pixel", "domain": "x"})).expect_err("iOS only");
    assert_eq!(err, "`defaults_read` isn't available on Android devices (it works on iOS)");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_prefs_schemas_type_every_parameter() {
    let write = crate::input_schema("prefs_write").expect("schema");
    assert_eq!(write["required"], json!(["device", "bundle_id", "store", "key", "value", "type"]));
    let types: Vec<&str> = Type::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(write["properties"]["type"]["enum"], json!(types), "the grammar names every writable type");
    assert_eq!(crate::input_schema("prefs_read").expect("schema")["required"], json!(["device", "bundle_id"]));
    let batch = crate::input_schema("prefs_batch").expect("schema");
    assert_eq!(batch["required"], json!(["device", "bundle_id", "store", "ops"]));
    assert_eq!(batch["properties"]["ops"], json!({"type": "array", "items": {"type": "object"}}));
    let watch = crate::input_schema("prefs_watch").expect("schema");
    assert_eq!(watch["required"], json!(["device", "bundle_id"]));
    assert_eq!(
        (watch["properties"]["cursor"]["type"].clone(), watch["properties"]["wait_ms"]["type"].clone()),
        (json!("string"), json!("integer"))
    );
}

/// #409: a long-lived server keeps the preference backends of the few device sets it was asked
/// about last, not one per set any client ever named.
#[cfg(target_os = "macos")]
#[test]
fn a_session_keeps_the_backends_of_a_bounded_number_of_device_sets() {
    let mut prefs = Session::default();
    let mut ios = crate::ios::Session::default();
    for n in 0..40 {
        ios.use_set(Ok(Some(format!("/nonexistent/simee-409/set-{n}"))));
        prefs.backend_on(Platform::Ios, &ios).expect("a backend");
    }
    assert!(prefs.sets_kept() <= sim_prefs_links::MAX_SETS, "{} backends kept", prefs.sets_kept());
}
