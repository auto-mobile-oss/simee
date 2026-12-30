use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;

use super::fake::Fake;
use super::*;

#[test]
fn stores_have_ids_the_other_methods_take() {
    let parse = |platform, id: &str| Store::parse(platform, "com.example", id);
    let shared = parse(Platform::Android, "shared_prefs/com.example_preferences.xml").expect("shared");
    assert_eq!((shared.kind, shared.name.as_str()), (StoreKind::SharedPreferences, "com.example_preferences"));
    assert_eq!(shared.id(), "shared_prefs/com.example_preferences.xml");
    let ds = parse(Platform::Android, "datastore/settings.preferences_pb").expect("datastore");
    assert_eq!((ds.kind, ds.id()), (StoreKind::DataStore, "datastore/settings.preferences_pb".to_owned()));
    for bad in ["settings", "shared_prefs/.xml", "shared_prefs/a/b.xml", "shared_prefs/../x.xml", "datastore/x.pb", "com.example"] {
        let err = parse(Platform::Android, bad).expect_err(bad);
        assert!(err.starts_with(&format!("`{bad}` isn't an Android preferences store")), "{err}");
    }
    assert_eq!(parse(Platform::Ios, "com.example").expect("app").kind, StoreKind::AppDomain);
    assert_eq!(parse(Platform::Ios, "group.com.example.shared").expect("group").kind, StoreKind::AppGroup);
    assert_eq!(parse(Platform::Ios, "com.apple.Preferences").expect("named").kind, StoreKind::Domain);
    assert!(parse(Platform::Ios, "../etc").is_err() && parse(Platform::Ios, "").is_err());
    assert_eq!(
        shared.to_json(),
        json!({"id": "shared_prefs/com.example_preferences.xml", "kind": "shared_preferences", "name": "com.example_preferences",
            "bundle_id": "com.example", "platform": "android"})
    );
}

fn change(key: &str, value: PrefValue) -> Change {
    Change {
        store: Store::new(StoreKind::AppDomain, "com.example", "com.example"),
        key: key.to_owned(),
        old: None,
        new: Some(value),
        at: Date::from_unix(0, 0),
    }
}

/// Polls `feed` from `cursor` until its head is `n` (the feed's thread has taken `n` changes).
fn until_head(feed: &Feed, cursor: &str, n: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let got = feed.poll(Some(cursor), Duration::from_millis(100));
        if got["cursor"].as_str().and_then(|c| c.split(':').nth(1)) == Some(&n.to_string()) {
            return;
        }
    }
    panic!("the feed never reached {n}");
}

#[test]
fn two_watchers_on_one_feed_do_not_hold_each_other_up() {
    let (tx, source) = sink();
    let feed = Feed::start(source, FEED_BYTES, Duration::from_secs(60)).expect("feed");
    let cursor = feed.poll(None, Duration::ZERO)["cursor"].as_str().expect("cursor").to_owned();
    // One watcher long-polls...
    let (waiting, from) = (feed.clone(), cursor.clone());
    let long = std::thread::spawn(move || {
        let start = Instant::now();
        (waiting.poll(Some(&from), Duration::from_secs(10)), start.elapsed())
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while feed.state().waiting == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(feed.state().waiting, 1, "the long poll is waiting");
    // ...while another reads with its cursor and comes straight back.
    let start = Instant::now();
    assert_eq!(feed.poll(Some(&cursor), Duration::ZERO)["events"], json!([]));
    assert!(start.elapsed() < Duration::from_millis(500), "not held by the waiting watcher: {:?}", start.elapsed());
    assert!(tx.send(change("k", PrefValue::Int(1))), "send");
    let (got, waited) = long.join().expect("long poll");
    assert_eq!(got["events"][0]["key"], "k");
    assert!(waited < Duration::from_secs(5), "woke on the change: {waited:?}");
    assert_eq!(feed.poll(Some(&cursor), Duration::ZERO)["events"].as_array().map(Vec::len), Some(1), "both see it");
}

#[test]
fn a_feed_keeps_its_byte_budget_and_counts_what_it_dropped() {
    let (tx, source) = sink();
    let each = change("k0", PrefValue::String("x".repeat(400))).size();
    let feed = Feed::start(source, each * 3 + each / 2, Duration::from_secs(60)).expect("feed");
    let cursor = feed.poll(None, Duration::ZERO)["cursor"].as_str().expect("cursor").to_owned();
    for i in 0..10 {
        assert!(tx.send(change(&format!("k{i}"), PrefValue::String("x".repeat(400)))), "send");
    }
    until_head(&feed, &cursor, 10);
    let got = feed.poll(Some(&cursor), Duration::ZERO);
    let keys: Vec<&str> = got["events"].as_array().expect("events").iter().filter_map(|e| e["key"].as_str()).collect();
    assert_eq!(keys, ["k7", "k8", "k9"], "the newest that fit");
    assert_eq!(got["missed"], 7);
    let state = feed.state();
    assert!(state.bytes <= state.capacity && state.bytes == each * 3, "{} of {}", state.bytes, state.capacity);
}

#[test]
fn an_idle_feed_stops_on_its_own_and_its_backend_stops_sending() {
    let fake = Fake::default();
    let mut backend = fake.clone();
    let store = Store::new(StoreKind::AppDomain, "com.example", "com.example");
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, Duration::from_millis(200), MAX_FEEDS)));
    let key = FeedKey { platform: Platform::Ios, device: "d".into(), app: "com.example".into(), store: None };
    let first = feed_for(&feeds, key.clone(), None, |sink| backend.watch("d", "com.example", None, sink)).expect("feed");
    // Nobody polls: its thread ends it, drops the receiver, and the backend's next send fails.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut n = 0;
    while fake.watchers() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        n += 1;
        backend.write("d", &store, "k", &PrefValue::Long(n)).expect("write");
    }
    assert_eq!(fake.watchers(), 0, "the backend stopped sending");
    let state = first.state();
    assert!(state.ended && state.events.is_empty(), "ended, and what it kept let go");
    drop(state);
    assert_eq!(first.poll(Some(&format!("{}:0", first.id)), Duration::ZERO)["ended"], true);
    // A call with its cursor still finds it ended; one without starts a new feed.
    let held = feed_for(&feeds, key.clone(), Some(first.id), |sink| backend.watch("d", "com.example", None, sink)).expect("feed");
    assert_eq!(held.id, first.id);
    let fresh = feed_for(&feeds, key, None, |sink| backend.watch("d", "com.example", None, sink)).expect("feed");
    assert_ne!(fresh.id, first.id);
    assert_eq!(fake.watchers(), 1);
}

#[test]
fn changes_between_two_reads_are_by_key() {
    let store = Store::new(StoreKind::SharedPreferences, "a", "a");
    let before: Entries =
        [("same".into(), PrefValue::Int(1)), ("gone".into(), PrefValue::Bool(true)), ("moved".into(), PrefValue::Int(1))].into();
    let after: Entries =
        [("same".into(), PrefValue::Int(1)), ("moved".into(), PrefValue::Long(1)), ("new".into(), PrefValue::Float(0.5))].into();
    let at = Date::from_unix(5, 0);
    let got: Vec<(String, Option<PrefValue>, Option<PrefValue>)> =
        changes(&store, &before, &after, at).into_iter().map(|c| (c.key, c.old, c.new)).collect();
    assert_eq!(
        got,
        [
            ("gone".to_owned(), Some(PrefValue::Bool(true)), None),
            ("moved".to_owned(), Some(PrefValue::Int(1)), Some(PrefValue::Long(1))),
            ("new".to_owned(), None, Some(PrefValue::Float(0.5))),
        ],
        "an int that became a long is a change"
    );
}

#[test]
fn a_backend_learns_its_feed_ended_without_sending_anything() {
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, Duration::from_millis(100), MAX_FEEDS)));
    let key = FeedKey { platform: Platform::Ios, device: "d".into(), app: "com.example".into(), store: None };
    let mut kept = None;
    let feed = feed_for(&feeds, key, None, |sink| {
        kept = Some(sink);
        Ok(())
    })
    .expect("feed");
    let sink = kept.expect("the backend got a sink");
    assert!(sink.is_open());
    // Nobody reads it and nothing changes: the feed ends, and the sink says so.
    let deadline = Instant::now() + Duration::from_secs(5);
    while sink.is_open() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!sink.is_open() && feed.state().ended, "closed by the feed ending, with no send");
    assert!(!sink.send(change("k", PrefValue::Int(1))), "and a send says so too");
}

#[test]
fn a_process_runs_at_most_so_many_feeds() {
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, FEED_IDLE, 2)));
    let key = |app: &str| FeedKey { platform: Platform::Ios, device: "d".into(), app: app.into(), store: None };
    let mut sinks = Vec::new();
    for app in ["a", "b"] {
        feed_for(&feeds, key(app), None, |sink| {
            sinks.push(sink);
            Ok(())
        })
        .expect(app);
    }
    let mut started = false;
    let Err(err) = feed_for(&feeds, key("c"), None, |_| {
        started = true;
        Ok(())
    }) else {
        panic!("a third feed started")
    };
    assert!(err.starts_with("2 preference feeds are running in this process, the most it runs"), "{err}");
    assert!(!started, "refused before the backend starts watching");
    // A running feed is still found by its callers.
    feed_for(&feeds, key("a"), None, |_| Err("not started again".into())).expect("found");
}

#[test]
fn a_fresh_read_asks_the_backend_for_one() {
    struct Fresh;
    impl Backend for Fresh {
        fn stores(&mut self, _: &str, app: &str) -> Result<Vec<Store>, String> {
            Ok(vec![Store::new(StoreKind::AppDomain, app, app)])
        }
        fn read(&mut self, _: &str, _: &Store) -> Result<Entries, String> {
            Ok([("from".to_owned(), PrefValue::String("file".into()))].into())
        }
        fn read_fresh(&mut self, _: &str, _: &Store) -> Result<Entries, String> {
            Ok([("from".to_owned(), PrefValue::String("cfprefsd".into()))].into())
        }
        fn write_batch(&mut self, _: &str, _: &Store, _: &[Op]) -> Result<WriteResult, String> {
            Err("no".into())
        }
        fn watch(&mut self, _: &str, _: &str, _: Option<&Store>, _: Sink) -> Result<(), String> {
            Err("no".into())
        }
    }
    let read = |p: Value| call(&mut Fresh, Platform::Ios, "D", "prefs_read", &p).expect("read")[0]["values"]["from"]["value"].clone();
    assert_eq!(read(json!({"bundle_id": "com.example"})), "file");
    assert_eq!(read(json!({"bundle_id": "com.example", "fresh": true})), "cfprefsd");
    assert_eq!(read(json!({"bundle_id": "com.example", "store": "com.example", "fresh": true})), "cfprefsd");
    let err = call(&mut Fresh, Platform::Ios, "D", "prefs_read", &json!({"bundle_id": "com.example", "fresh": "yes"}));
    assert!(err.is_err(), "fresh is a bool");
}

#[test]
fn both_platforms_have_a_backend() {
    let mut session = Session::default();
    // A session's Android backend asks the device (here: an AVD that doesn't exist).
    let err = call(&mut *session.android, Platform::Android, "simee-no-such-avd-179", "prefs_stores", &json!({"bundle_id": "com.example"}));
    let err = err.expect_err("no such AVD");
    assert!(err.contains("simee-no-such-avd-179"), "{err}");
    // The Android backend answers from the device: here the fake one of `android/tests.rs`, whose
    // app has a SharedPreferences store, read through the same call a session makes.
    #[cfg(unix)]
    {
        use super::android::tests::{APP, SETTINGS, fixture};
        let f = fixture("both-platforms");
        f.put("shared_prefs/settings.xml", SETTINGS.as_bytes());
        session.android = Box::new(f.backend());
        let read = call(
            &mut *session.android,
            Platform::Android,
            "phone",
            "prefs_read",
            &json!({"bundle_id": APP, "store": "shared_prefs/settings.xml"}),
        )
        .expect("the Android backend reads the device's store");
        assert_eq!(read[0]["values"]["name"], json!({"type": "string", "value": "Ada"}), "{read}");
    }
    // The iOS backend answers from the device's files (here: a device that doesn't exist).
    let udid = "1111AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000";
    let err = call(&mut *session.ios, Platform::Ios, udid, "prefs_stores", &json!({"bundle_id": "com.example"})).expect_err("no device");
    #[cfg(target_os = "macos")]
    assert!(err.ends_with(&format!("doesn't exist: is `{udid}` a simulator of the default device set?")), "{err}");
    #[cfg(not(target_os = "macos"))]
    assert_eq!(err, "app preferences (`prefs_*`) are not yet available on iOS devices");
}

#[test]
fn a_backends_watch_starts_without_holding_the_feeds_lock() {
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, FEED_IDLE, MAX_FEEDS)));
    let key = FeedKey { platform: Platform::Ios, device: "d".into(), app: "com.example".into(), store: None };
    let mut free = false;
    let mut kept = None;
    feed_for(&feeds, key.clone(), None, |sink| {
        // Another feed's caller could take the lock now.
        free = feeds.try_lock().is_ok();
        kept = Some(sink);
        Ok(())
    })
    .expect("feed");
    assert!(free, "the lock is free while the backend starts");
    // Two starts of one feed at once: the first one in is kept, the other's sink closes.
    let (late, source) = sink();
    let first = with_feeds(&feeds, |f| f.find(&key, None)).expect("find").expect("running");
    let again = with_feeds(&feeds, |f| f.insert(key.clone(), None, source)).expect("insert");
    assert_eq!(again.id, first.id);
    assert!(!late.is_open(), "the second start's sink is closed");
    assert!(kept.is_some_and(|s| s.is_open()), "the kept feed's isn't");
}

fn fake_with(store: &Store, key: &str) -> Fake {
    Fake::default().with_store(store.clone(), [(key.to_owned(), PrefValue::Int(1))].into())
}

#[test]
fn a_delete_says_whether_the_key_was_there() {
    let store = Store::new(StoreKind::AppDomain, "com.example", "com.example");
    let mut fake = fake_with(&store, "there");
    let del = |fake: &mut Fake, key: &str| {
        call(fake, Platform::Ios, "D", "prefs_delete", &json!({"bundle_id": "com.example", "store": "com.example", "key": key}))
            .expect("delete")
    };
    assert_eq!(del(&mut fake, "there")["existed"], json!(true));
    assert_eq!(del(&mut fake, "there")["existed"], json!(false), "the second delete finds nothing");
    assert_eq!(del(&mut fake, "never")["existed"], json!(false));
    // A store that can't be read: the key's presence is unknown, and the delete still goes through.
    fake.unreadable(&store);
    assert_eq!(del(&mut fake, "k")["existed"], Value::Null);
}

#[test]
fn a_store_that_is_not_there_is_not_read_as_empty() {
    /// iOS's file read: a domain with no file reads as no keys.
    struct Files;
    impl Backend for Files {
        fn stores(&mut self, _: &str, app: &str) -> Result<Vec<Store>, String> {
            Ok(vec![Store::new(StoreKind::AppDomain, app, app)])
        }
        fn read(&mut self, _: &str, _: &Store) -> Result<Entries, String> {
            Ok(Entries::new())
        }
        fn write_batch(&mut self, _: &str, _: &Store, _: &[Op]) -> Result<WriteResult, String> {
            Err("no".into())
        }
        fn watch(&mut self, _: &str, _: &str, _: Option<&Store>, _: Sink) -> Result<(), String> {
            Err("no".into())
        }
    }
    let read = |id: &str| call(&mut Files, Platform::Ios, "D", "prefs_read", &json!({"bundle_id": "com.example", "store": id}));
    // Listed, and empty: the app's domain before it has written anything.
    assert_eq!(read("com.example").expect("listed")[0]["values"], json!({}));
    for unknown in ["group.com.example.nope", "com.example.other"] {
        let err = read(unknown).expect_err(unknown);
        assert!(err.contains(&format!("`{unknown}` isn't one of com.example's preferences stores")), "{err}");
    }
}

#[test]
fn a_malformed_watch_cursor_is_refused_not_restarted() {
    let mut fake = fake_with(&Store::new(StoreKind::AppDomain, "com.example", "com.example"), "k");
    for bad in ["garbage", "1", "a:b", "1:", ":2"] {
        let err = call(&mut fake, Platform::Ios, "D", "prefs_watch", &json!({"bundle_id": "com.example", "cursor": bad})).expect_err(bad);
        assert!(err.contains(&format!("`cursor` `{bad}` isn't a prefs_watch cursor")), "{err}");
    }
}
