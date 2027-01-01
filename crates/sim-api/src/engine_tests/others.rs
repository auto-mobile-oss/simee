//! What a caller is told of the others on its device, over one record as two processes' would be (#6419).

#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use sim_api_engine::others::{KEY, as_client, begin, store, use_test_store};
use sim_core::device_activity::{Actor, Store};
use sim_core::device_lease_store::now_ms;
use sim_core::scratch::Scratch;

use crate::session::Session;

/// A record of this thread's own, until the test ends.
struct Rig {
    dir: Scratch,
}

impl Rig {
    fn new() -> Rig {
        crate::table::register_table();
        let dir = Scratch::new("others");
        let store: &'static Store = Box::leak(Box::new(Store::new(dir.path().join("activity"))));
        use_test_store(Some(store));
        Rig { dir }
    }

    /// The same record, as another process has it.
    fn elsewhere(&self) -> Store {
        Store::new(self.dir.path().join("activity"))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        use_test_store(None);
    }
}

/// A simulator's UDID, which needs no lookup; one a test, as places are the process's.
fn udid(n: u8) -> String {
    format!("6419AAAA-0000-4000-8000-0000000000{n:02}")
}

const DESKTOP: Actor<'static> = Actor { id: "desktop", owner: None, name: "simee-desktop" };

/// The end of a call that answered `result`.
fn ended(s: &mut Session, method: &str, p: &Value, result: Value) -> Value {
    begin(s, method, p).end(s, method, p, Ok(result)).unwrap()
}

#[test]
fn a_tap_in_the_desktop_is_in_an_agents_next_result_and_its_own_never_are() {
    let rig = Rig::new();
    let (mut s, device) = (Session::default(), udid(1));
    let p = json!({"device": device});
    as_client("an-agent", || {
        assert_eq!(ended(&mut s, "screen", &p, json!({"width": 1})), json!({"width": 1}), "its first call: nothing came before");
        assert_eq!(ended(&mut s, "tap", &p, json!({"ok": 1})), json!({"ok": 1}));
        assert_eq!(ended(&mut s, "screen", &p, json!({"width": 1})), json!({"width": 1}), "its own");
        // Lowercase, as leases key a simulator.
        rig.elsewhere().update(&device.to_ascii_lowercase(), |a| a.note(DESKTOP, "touch", now_ms())).unwrap();
        // Nothing to put a key in: the news waits.
        assert_eq!(ended(&mut s, "tap", &p, Value::Null), Value::Null);
        assert_eq!(ended(&mut s, "apps", &p, json!([1])), json!([1]));
        let told = ended(&mut s, "screen", &p, json!({"width": 1}));
        let by = &told[KEY]["by"];
        assert_eq!(
            (by[0]["who"].as_str(), by[0]["actions"].as_u64(), by[0]["last"].as_str()),
            (Some("simee-desktop"), Some(1), Some("touch"))
        );
        assert!(by.as_array().unwrap().len() == 1 && by[0]["ago_ms"].as_u64().unwrap() < 60_000, "{told}");
        assert!(told[KEY].get("app_changed").is_none(), "it never saw an app: {told}");
        assert_eq!(ended(&mut s, "screen", &p, json!({})), json!({}), "once");
    });
    // Another client of the same process did hear of the agent's taps.
    as_client("another", || {
        ended(&mut s, "screen", &p, json!({}));
        as_client("an-agent", || ended(&mut s, "swipe", &p, Value::Null));
        assert_eq!(ended(&mut s, "screen", &p, json!({}))[KEY]["by"][0]["who"], "an-agent");
    });
}

#[test]
fn an_owner_is_told_across_processes_and_reads_are_no_news() {
    let rig = Rig::new();
    let (mut s, device) = (Session::default(), udid(2));
    let mine = json!({"device": device, "owner": "lane-a"});
    ended(&mut s, "screen", &mine, json!({}));
    let theirs = json!({"device": device, "owner": "lane-b"});
    as_client("b", || {
        ended(&mut s, "screenshot", &theirs, json!({}));
        ended(&mut s, "touch", &json!({"device": device, "owner": "lane-b", "phase": "down"}), Value::Null);
        for phase in ["move", "move", "up"] {
            ended(&mut s, "touch", &json!({"device": device, "owner": "lane-b", "phase": phase}), Value::Null);
        }
    });
    // The place is in the record, which a new process reads.
    let record = rig.elsewhere().read(&device.to_ascii_lowercase());
    let me = Actor { id: "a new process", owner: Some("lane-a"), name: "simee-cli" };
    assert_eq!(record.since(me, record.place_of("lane-a").unwrap(), now_ms()).others.len(), 1);
    let told = ended(&mut s, "screen", &mine, json!({}));
    assert_eq!(told[KEY]["by"].as_array().unwrap().len(), 1, "{told}");
    assert_eq!((&told[KEY]["by"][0]["who"], &told[KEY]["by"][0]["actions"]), (&json!("lane-b"), &json!(1)), "a drag is one");
}

#[test]
fn a_call_inside_another_and_a_failed_one_are_not_noted() {
    let _rig = Rig::new();
    let (mut s, device) = (Session::default(), udid(3));
    let p = json!({"device": device});
    let outer = begin(&s, "act", &p);
    ended(&mut s, "tap", &p, Value::Null);
    outer.end(&mut s, "act", &p, Ok(Value::Null)).unwrap();
    assert!(begin(&s, "tap", &p).end(&mut s, "tap", &p, Err("no".into())).is_err());
    assert_eq!(store().unwrap().read(&device.to_ascii_lowercase()).next(), 1, "the outer call alone");
    // A device that was deleted leaves nothing.
    ended(&mut s, "delete", &p, Value::Null);
    assert_eq!(store().unwrap().read(&device.to_ascii_lowercase()).next(), 0);
}

#[test]
fn a_result_that_shows_the_screen_says_whether_it_changed() {
    let rig = Rig::new();
    let (mut s, device) = (Session::default(), udid(4));
    let p = json!({"device": device});
    let observed = |app: &str, key: &str| json!({"primary_window": {"app": app}, "screen_identity": {"key": key}});
    let tap = || rig.elsewhere().update(&udid(4).to_ascii_lowercase(), |a| a.note(DESKTOP, "tap", now_ms())).unwrap();
    as_client("looks", || {
        ended(&mut s, "observe", &p, observed("com.a", "home"));
        tap();
        let told = ended(&mut s, "observe", &p, observed("com.a", "settings"));
        assert_eq!((&told[KEY]["app_changed"], &told[KEY]["screen_changed"]), (&json!(false), &json!(true)), "{told}");
        tap();
        let told = ended(&mut s, "foreground", &p, json!({"bundle_id": "com.b"}));
        assert_eq!((&told[KEY]["app_changed"], told[KEY].get("screen_changed")), (&json!(true), None), "{told}");
    });
}
