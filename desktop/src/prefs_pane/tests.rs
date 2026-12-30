use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use sim_api::Session;

use super::*;
use crate::Action;
use crate::registry::testing::{info, press, settle, window};

// ----- model ------------------------------------------------------------------------------------

#[test]
fn typed_values_for_prefs_write() {
    assert_eq!(typed("string", " hi "), Ok(json!(" hi ")), "a string is kept as typed");
    assert_eq!(typed("int", " 42 "), Ok(json!(42)));
    assert!(typed("int", "3000000000").is_err(), "past an int's range");
    assert_eq!(typed("long", "3000000000"), Ok(json!(3_000_000_000i64)));
    assert_eq!(typed("double", "1.5"), Ok(json!(1.5)));
    assert_eq!(typed("bool", "true"), Ok(json!(true)));
    assert!(typed("long", "4.2").is_err() && typed("float", "nan").is_err() && typed("bool", "yes").is_err());
    assert_eq!(typed("date", "2026-12-03T10:00:00Z"), Ok(json!("2026-12-03T10:00:00Z")));
    assert!(typed("date", "yesterday").is_err());
    assert_eq!(typed("data", "aGk="), Ok(json!("aGk=")));
    assert!(typed("data", "not base64!").is_err() && typed("data", "abc").is_err());
    assert_eq!(typed("string_set", "a, b ,c"), Ok(json!(["a", "b", "c"])));
    assert_eq!(typed("string_set", r#"["x, y", "z"]"#), Ok(json!(["x, y", "z"])), "JSON keeps commas");
    assert!(typed("string_set", "a, a").is_err_and(|e| e.contains("twice")));
    assert_eq!(typed("array", ""), Ok(json!([])));
    assert_eq!(
        typed("array", r#"["a", 1, 2.5, true, {"type": "date", "value": "2026-01-01T00:00:00Z"}]"#),
        Ok(json!([
            {"type": "string", "value": "a"},
            {"type": "long", "value": 1},
            {"type": "double", "value": 2.5},
            {"type": "bool", "value": true},
            {"type": "date", "value": "2026-01-01T00:00:00Z"}
        ]))
    );
    assert_eq!(typed("dictionary", r#"{"k": ["v"]}"#), Ok(json!({"k": {"type": "array", "value": [{"type": "string", "value": "v"}]}})));
    assert!(typed("dictionary", "[1]").is_err() && typed("array", "[null]").is_err());
    assert!(typed("unsupported", "x").is_err_and(|e| e.contains("read-only")));
}

#[test]
fn stores_read_sorted_with_errors_kept() {
    let v = json!([
        {"store": {"id": "shared_prefs/a.xml", "kind": "shared_preferences", "name": "a.xml"}, "values": {"z": {"type": "bool", "value": false}, "b": {"type": "string_set", "value": ["x", "y"]}}},
        {"store": {"id": "group.x", "kind": "app_group"}, "error": "unreadable"}
    ]);
    let s = stores(&v);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["b", "z"]);
    assert!(s[0].entries[0].editable() && !s[0].entries[1].editable(), "a set has a field, a bool its switch");
    assert_eq!(s[0].entries[0].shown(), "{x, y}");
    assert_eq!((s[1].name.as_str(), s[1].error.as_deref()), ("group.x", Some("unreadable")));
    assert!(stores(&json!({})).is_empty());
    let listed = store_list(&json!([{"id": "d", "kind": "datastore", "name": "d.preferences_pb"}, {"kind": "x"}]));
    assert_eq!(listed.len(), 1, "a store without an id is skipped");
    assert_eq!(types_for(&listed[0].kind), ["string", "int", "long", "float", "double", "bool", "string_set", "data"]);
    assert!(types_for("app_domain").contains(&"dictionary") && !types_for("shared_preferences").contains(&"double"));
}

#[test]
fn containers_show_their_size() {
    assert_eq!(shown("array", &json!([{"type": "long", "value": 1}])), "1 item");
    assert_eq!(shown("dictionary", &json!({})), "0 keys");
    assert_eq!(shown("unsupported", &json!({"native": "CFUUID", "raw": "x"})), "CFUUID (read-only)");
    assert_eq!(edit_text("string_set", &json!(["a"])), r#"["a"]"#);
}

#[test]
fn the_feed_counts_changes_highlights_keys_and_asks_for_a_read() {
    let mut p = Prefs::default();
    p.pick("com.example".into());
    assert!(!p.watched(&json!({"cursor": "1:0", "events": []})));
    assert_eq!(p.cursor.as_deref(), Some("1:0"));
    let ev = |key: &str, old: i64, new: i64| json!({"store": "s", "key": key, "old": {"type": "long", "value": old}, "new": {"type": "long", "value": new}, "at": "t"});
    assert!(p.watched(&json!({"cursor": "1:3", "events": [ev("a", 1, 2), ev("b", 0, 1), ev("a", 2, 3)]})));
    assert_eq!(p.changes, 3);
    assert_eq!(p.recent.len(), 2, "a key once, its newest change");
    assert_eq!(p.recent[0].line(), "a: 2 → 3");
    assert!(p.is_recent("s", "b") && !p.is_recent("s", "c") && !p.is_recent("t", "a"));
    assert!(!p.watched(&json!({"cursor": "1:3", "events": []})));
    assert_eq!(p.recent.len(), 2, "kept until the next change");
    assert!(p.watched(&json!({"cursor": "2:0", "events": [], "reset": true})), "a reset reads again");
    assert!(!p.watched(&json!({"events": [], "ended": true})));
    assert_eq!(p.cursor, None, "an ended feed starts anew");
    let removed = Seen { store: "s".into(), key: "k".into(), old: json!({"type": "bool", "value": true}), new: Value::Null };
    assert_eq!(removed.line(), "k: removed (was true)");
}

#[test]
fn the_picker_lists_the_devices_own_apps_first() {
    let apps = ["com.apple.Preferences", "com.zeta.app", "com.android.settings", "com.alpha.app"].map(String::from);
    assert_eq!(picker_order(&apps), ["com.alpha.app", "com.zeta.app", "com.android.settings", "com.apple.Preferences"]);
}

fn tree() -> Value {
    json!({
        "name": {"type": "string", "value": "Ada"},
        "limits": {"type": "dictionary", "value": {"daily": {"type": "long", "value": 5}}},
        "tags": {"type": "array", "value": [{"type": "string", "value": "a"}]}
    })
}

#[test]
fn a_leaf_is_found_and_replaced_by_its_path() {
    let v = tree();
    let daily = [Seg::Key("limits".into()), Seg::Key("daily".into())];
    assert_eq!(child_at(&v, &daily), Some(&json!({"type": "long", "value": 5})));
    assert_eq!(child_at(&v, &[Seg::Key("tags".into()), Seg::Index(0)]).map(|c| &c["value"]), Some(&json!("a")));
    assert_eq!(child_at(&v, &[Seg::Key("nope".into())]), None);
    let out = set_at(&v, &daily, json!({"type": "long", "value": 9})).expect("there");
    assert_eq!(out["limits"]["value"]["daily"], json!({"type": "long", "value": 9}));
    assert_eq!(out["name"], v["name"], "the rest is kept");
    assert_eq!(set_at(&v, &[Seg::Key("tags".into()), Seg::Index(3)], json!(null)), None, "a path that's gone");
    assert_eq!(
        children(&v).into_iter().map(|(s, _)| s).collect::<Vec<_>>(),
        [Seg::Key("limits".into()), Seg::Key("name".into()), Seg::Key("tags".into())]
    );
    assert_ne!(node_id("s", "k", &[Seg::Index(0)]), node_id("s", "k", &[Seg::Key("0".into())]));
}

fn prefs_with_tree() -> Prefs {
    let mut p = Prefs::default();
    p.pick("app".into());
    p.stores = stores(&json!([{"store": {"id": "app", "kind": "app_domain", "name": "app"}, "values": {
        "profile": {"type": "dictionary", "value": tree()},
        "count": {"type": "long", "value": 1}
    }}]));
    p
}

#[test]
fn an_edited_leaf_writes_its_top_level_key() {
    let mut p = prefs_with_tree();
    p.begin_edit(Editing {
        store: "app".into(),
        key: "profile".into(),
        path: vec![Seg::Key("limits".into()), Seg::Key("daily".into())],
        ty: "long".into(),
    });
    assert_eq!(p.edit.text, "5", "the field starts from the value");
    p.edit = TextEdit::new("12");
    let w = p.commit().expect("a write");
    assert_eq!((w.store.as_str(), w.key.as_str(), w.ty.as_str()), ("app", "profile", "dictionary"));
    assert_eq!(w.value["limits"]["value"]["daily"]["value"], json!(12));
    p.edit = TextEdit::new("lots");
    assert!(p.commit().is_err_and(|e| e.contains("whole number")));
    // A key edited itself writes its own type.
    p.begin_edit(Editing { store: "app".into(), key: "count".into(), path: Vec::new(), ty: "long".into() });
    p.edit = TextEdit::new("2");
    assert_eq!(p.commit(), Ok(Write { store: "app".into(), key: "count".into(), ty: "long".into(), value: json!(2) }));
    // The key went away under the edit.
    p.stores.clear();
    assert!(p.write_at("app", "profile", &[Seg::Key("name".into())], "string", json!("x")).is_err());
}

#[test]
fn the_add_form_checks_its_key_and_value() {
    let mut p = prefs_with_tree();
    p.known = store_list(&json!([{"id": "app", "kind": "app_domain", "name": "app"}]));
    p.begin_add("app");
    assert_eq!(p.adding.as_ref().map(|a| a.ty.as_str()), Some("string"));
    assert!(p.add().is_err_and(|e| e.contains("name")));
    p.add_key = TextEdit::new("count");
    assert!(p.add().is_err_and(|e| e.contains("already")));
    p.add_key = TextEdit::new(" fresh ");
    p.add_value = TextEdit::new("v");
    assert_eq!(p.add(), Ok(Write { store: "app".into(), key: "fresh".into(), ty: "string".into(), value: json!("v") }));
    if let Some(a) = &mut p.adding {
        a.ty = "bool".into();
    }
    assert!(p.add().is_err());
}

/// The answers `crates/sim-prefs-links/src/prefs/android.rs` and the iOS backend give: Android always
/// says `visible: now`, with what it did to the app; iOS says `now` and `untouched`.
#[test]
fn a_change_says_what_the_app_sees() {
    // The notes the Android backend writes (crates/sim-prefs-links/src/prefs/android.rs): they say the app
    // was stopped, so the line says it once.
    let why = "it was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write";
    let stopped = Change::of(
        &json!({"key": "k", "visible": "now", "app": "stopped", "note": format!("{why}; it stays stopped and reads the new values when it starts")}),
        false,
        "a",
    );
    assert!(stopped.needs_launch(), "Android's stopped app offers Launch");
    assert_eq!(
        stopped.line(),
        "Wrote k. It was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write; it stays stopped and reads the new values when it starts."
    );
    assert!(!stopped.line().contains("sees it now"), "a stopped app doesn't see it now");
    assert_eq!(stopped.bundle, "a");
    let relaunched =
        Change::of(&json!({"key": "k", "visible": "now", "app": "relaunched", "note": format!("{why}, then launched again")}), true, "a");
    assert!(!relaunched.needs_launch());
    assert_eq!(
        relaunched.line(),
        "Deleted k: the app sees it now. It was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write, then launched again."
    );
    assert_eq!(relaunched.line().matches("was stopped").count(), 1, "the line says the app was stopped once: {}", relaunched.line());
    // Without a note, the line says what happened itself.
    let bare = Change::of(&json!({"key": "k", "visible": "now", "app": "relaunched"}), false, "a");
    assert_eq!(bare.line(), "Wrote k: the app was stopped first, then launched again, and sees it now.");
    let bare = Change::of(&json!({"key": "k", "visible": "now", "app": "stopped"}), false, "a");
    assert!(bare.line().starts_with("Wrote k: the app was stopped first"), "{}", bare.line());
    let now = Change::of(&json!({"key": "k", "visible": "now", "app": "untouched"}), true, "a");
    assert!(!now.needs_launch());
    assert_eq!(now.line(), "Deleted k: the app sees it now.");
    let tool = delete_tool("s", "k", true);
    assert!(tool.destructive && tool.consequence == DELETE_STOPS);
    assert_eq!(tool.does, crate::tools::Does::Act(Action::Debug(DebugAction::PrefsDelete { store: "s".into(), key: "k".into() })));
}

// ----- the window -------------------------------------------------------------------------------

fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
    info(rt, key).and_then(|e| e.text).unwrap_or_default()
}

fn ios(s: &mut State) {
    super::scene(s, false);
}

fn android(s: &mut State) {
    super::scene(s, true);
}

/// The key stem of the iOS demo's `key` in its app domain.
fn stem(rt: &rune::Runtime<State>, key: &str) -> String {
    let p = &rt.state.debug.prefs;
    let store = &p.stores[0];
    let i = store.entries.iter().position(|e| e.key == key).expect("the demo key");
    format!("pref-{}-{i}", slug(&store.id))
}

#[test]
fn the_pane_shows_stores_keys_trees_and_what_changed() {
    let mut rt = window(ios);
    rt.poll = None;
    assert!(info(&rt, "panel-preferences").is_some());
    assert!(info(&rt, "prefs-stores").is_some(), "two stores: a store picker");
    let count = stem(&rt, "launch_count");
    assert!(info(&rt, &format!("{count}-changed")).is_some(), "the feed's change is highlighted");
    assert!(info(&rt, &format!("{}-changed", stem(&rt, "zoom"))).is_none());
    assert_eq!(texts(&rt, "prefs-recent-0"), "launch_count: 41 → 42");
    let profile = stem(&rt, "profile");
    assert_eq!(texts(&rt, &format!("{profile}-value")), "3 keys");
    assert!(info(&rt, &format!("{profile}-0")).is_some(), "the open dictionary lists its keys");
    let ids = stem(&rt, "recent_ids");
    assert!(info(&rt, &format!("{ids}-0")).is_none(), "closed");
    press(&mut rt, &format!("{ids}-toggle"));
    assert_eq!(texts(&rt, &format!("{ids}-0-value")), "a1", "opened");
    // One store at a time.
    press(&mut rt, "prefs-store-pick-group-com-example-shop");
    assert!(info(&rt, &count).is_none() && info(&rt, "prefs-store-group-com-example-shop").is_some());
    press(&mut rt, "prefs-store-all");
    assert!(info(&rt, &count).is_some());
}

#[test]
fn a_tree_leaf_edits_in_place_and_saves_the_whole_key() {
    let mut rt = window(ios);
    rt.poll = None;
    let profile = stem(&rt, "profile");
    // `profile`'s keys sorted: limits, name, vip.
    press(&mut rt, &format!("{profile}-1-value"));
    assert!(info(&rt, "pref-edit").is_some(), "a field in place");
    assert_eq!(rt.state.debug.prefs.edit.text, "Ada");
    rt.state.debug.prefs.edit = TextEdit::new("Grace");
    press(&mut rt, "pref-edit-save");
    let [Action::Debug(DebugAction::PrefsCommit)] = rt.state.actions.as_slice() else { panic!("{:?}", rt.state.actions) };
    let w = rt.state.debug.prefs.commit().expect("a write");
    assert_eq!((w.key.as_str(), w.ty.as_str()), ("profile", "dictionary"));
    assert_eq!(w.value["name"]["value"], json!("Grace"));
    assert_eq!(w.value["vip"]["value"], json!(true), "the other keys go back as they were");
    rt.state.actions.clear();
    press(&mut rt, "pref-edit-cancel");
    assert!(rt.state.debug.prefs.editing.is_none() && rt.state.actions.is_empty());
    // A bool in the tree flips with its switch, writing the whole key.
    press(&mut rt, &format!("{profile}-2-value"));
    let [Action::Debug(DebugAction::PrefsWrite { key, ty, value, .. })] = rt.state.actions.as_slice() else {
        panic!("{:?}", rt.state.actions)
    };
    assert_eq!((key.as_str(), ty.as_str(), &value["vip"]["value"]), ("profile", "dictionary", &json!(false)));
}

#[test]
fn delete_asks_first() {
    let mut rt = window(ios);
    rt.poll = None;
    let api = stem(&rt, "api_base");
    press(&mut rt, &format!("{api}-delete"));
    assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, nothing ran");
    assert!(texts(&rt, "tool-confirm-body").contains("api_base"));
    press(&mut rt, "tool-confirm-cancel");
    assert!(rt.state.actions.is_empty(), "Cancel deletes nothing");
    press(&mut rt, &format!("{api}-delete"));
    press(&mut rt, "tool-confirm-yes");
    let app = rt.state.debug.prefs.app.clone().expect("an app");
    assert_eq!(rt.state.actions, [Action::Debug(DebugAction::PrefsDelete { store: app, key: "api_base".into() })]);
}

#[test]
fn android_shows_its_stores_with_add_and_the_relaunch_note() {
    let mut rt = window(android);
    rt.poll = None;
    assert!(info(&rt, "panel-preferences").is_some(), "no empty state: Android is live (#180)");
    assert!(texts(&rt, "prefs-about").contains("stops the app"));
    press(&mut rt, "prefs-add-shared-prefs-settings-xml");
    assert!(info(&rt, "prefs-add").is_some());
    assert!(info(&rt, "prefs-add-relaunch").is_some(), "says a running app is stopped");
    assert!(info(&rt, "prefs-add-type-string_set").is_some() && info(&rt, "prefs-add-type-double").is_none(), "what the file holds");
    press(&mut rt, "prefs-add-type-int");
    assert_eq!(rt.state.debug.prefs.adding.as_ref().map(|a| a.ty.as_str()), Some("int"));
    press(&mut rt, "prefs-add-save");
    assert_eq!(rt.state.actions, [Action::Debug(DebugAction::PrefsAdd)]);

    let mut rt = window(relaunch_scene);
    rt.poll = None;
    assert_eq!(rt.state.debug.prefs.change.as_ref().map(|c| c.visible.as_str()), Some("now"), "the answer Android gives");
    assert!(texts(&rt, "prefs-change-line").contains("reads the new values when it starts"));
    press(&mut rt, "prefs-launch");
    let [Action::Debug(DebugAction::Api { method: "launch", params, .. })] = rt.state.actions.as_slice() else {
        panic!("{:?}", rt.state.actions)
    };
    assert_eq!(params["bundle_id"], json!("com.example.shop"));
}

#[test]
fn every_scene_renders() {
    for (name, scene) in &SCENES {
        let mut rt = window(*scene);
        rt.poll = None;
        settle(&mut rt);
        assert!(info(&rt, "panel-preferences").is_some(), "{name}");
    }
    let rt = window(edit_scene);
    assert!(info(&rt, "pref-edit").is_some());
    let rt = window(add_scene);
    assert!(info(&rt, "prefs-add").is_some());
    let rt = window(delete_scene);
    assert!(info(&rt, "tool-confirm-sheet").is_some());
}

// ----- with the API -----------------------------------------------------------------------------

static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

fn fake(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
    answer(s, method, p)
}

/// The fake's answers, without recording the call (for a test running beside one that reads
/// [`CALLS`]).
fn answer(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "prefs_write" if p["key"] == "refused" => Err("refused".into()),
        // Android's answer when the app was running (`prefs/android.rs`).
        "prefs_delete" | "prefs_write" => Ok(json!({"store": p["store"], "key": p["key"], "visible": "now", "app": "stopped",
            "note": "it was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write; it stays stopped and reads the new values when it starts"})),
        "prefs_read" => Ok(json!([{"store": {"id": "shared_prefs/settings.xml", "kind": "shared_preferences", "name": "settings.xml"},
            "values": {"left": {"type": "string", "value": "x"}}}])),
        "prefs_stores" => Ok(json!([{"id": "shared_prefs/settings.xml", "kind": "shared_preferences", "name": "settings.xml"}])),
        _ => Ok(json!([])),
    }
}

fn pump(s: &mut State) {
    let (start, mut idle) = (Instant::now(), 0);
    while idle < 3 {
        assert!(start.elapsed() < Duration::from_secs(10), "the jobs finished");
        let (changed, _) = s.debug.drain();
        idle = if s.debug.busy == 0 && !changed { idle + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A confirmed delete and the add form's write reach the API, read the stores again, and the
/// answer's relaunch note shows.
#[test]
fn delete_and_add_reach_the_api_and_say_what_the_app_sees() {
    let mut rt = window(android);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), fake);
    // Aimed at the fake's device, which starts the pane over: the demo's app again.
    rt.state.debug.aim("A", true);
    demo(&mut rt.state.debug, true);
    CALLS.lock().expect("calls").clear();
    rt.state.debug.perform("A", DebugAction::PrefsDelete { store: "shared_prefs/settings.xml".into(), key: "api_base".into() });
    pump(&mut rt.state);
    let calls: Vec<(String, Value)> = CALLS.lock().expect("calls").drain(..).collect();
    assert_eq!(calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["prefs_delete", "prefs_read"]);
    assert_eq!(calls[0].1["key"], json!("api_base"));
    assert_eq!(calls[0].1["bundle_id"], json!("com.example.shop"));
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert!(change.deleted && change.needs_launch());
    assert_eq!(rt.state.debug.prefs.stores[0].entries[0].key, "left", "read again");
    rt.update(|_, _| {});
    settle(&mut rt);
    assert!(texts(&rt, "prefs-change-line").starts_with("Deleted api_base"));
    assert!(info(&rt, "prefs-launch").is_some());

    rt.state.debug.prefs.begin_add("shared_prefs/settings.xml");
    rt.state.debug.prefs.add_key = TextEdit::new("n");
    rt.state.debug.prefs.add_value = TextEdit::new("7");
    if let Some(a) = &mut rt.state.debug.prefs.adding {
        a.ty = "int".into();
    }
    rt.state.debug.perform("A", DebugAction::PrefsAdd);
    pump(&mut rt.state);
    let calls: Vec<(String, Value)> = CALLS.lock().expect("calls").drain(..).collect();
    let write = calls.iter().find(|(m, _)| m == "prefs_write").expect("a write");
    assert_eq!((&write.1["key"], &write.1["type"], &write.1["value"]), (&json!("n"), &json!("int"), &json!(7)));
    assert!(rt.state.debug.prefs.adding.is_none(), "the form closes");

    // A refused add writes nothing and says why.
    rt.state.debug.prefs.begin_add("shared_prefs/settings.xml");
    rt.state.debug.perform("A", DebugAction::PrefsAdd);
    pump(&mut rt.state);
    assert!(CALLS.lock().expect("calls").is_empty());
    assert!(rt.state.debug.prefs.error.as_deref().is_some_and(|e| e.contains("name")));
}

/// A write's answer that lands after another app was picked (adb takes seconds to stop the app)
/// is dropped: neither its line nor its Launch shows under the new app, and nor does its error.
#[test]
fn a_late_write_answer_never_lands_under_another_app() {
    let mut rt = window(android);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), answer);
    rt.state.debug.aim("A", true);
    demo(&mut rt.state.debug, true);
    let write = |key: &str| DebugAction::PrefsWrite {
        store: "shared_prefs/settings.xml".into(),
        key: key.into(),
        ty: "string".into(),
        value: json!("v"),
    };
    rt.state.debug.perform("A", write("api_base"));
    rt.state.debug.perform("A", DebugAction::PrefsApp("com.example.notes".into()));
    pump(&mut rt.state);
    assert_eq!(rt.state.debug.prefs.app.as_deref(), Some("com.example.notes"));
    assert_eq!(rt.state.debug.prefs.change, None, "the shop's answer is dropped");
    rt.update(|_, _| {});
    settle(&mut rt);
    assert!(info(&rt, "prefs-change").is_none() && info(&rt, "prefs-launch").is_none());

    // A refused write's error is the old app's too.
    rt.state.debug.perform("A", DebugAction::PrefsApp("com.example.shop".into()));
    pump(&mut rt.state);
    rt.state.debug.perform("A", write("refused"));
    rt.state.debug.perform("A", DebugAction::PrefsApp("com.example.notes".into()));
    pump(&mut rt.state);
    assert_eq!(rt.state.debug.prefs.error, None);

    // The same write with the app kept shows, and Launch starts the app it was for.
    rt.state.debug.perform("A", write("api_base"));
    pump(&mut rt.state);
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert_eq!((change.bundle.as_str(), change.needs_launch()), ("com.example.notes", true));
    rt.update(|_, _| {});
    settle(&mut rt);
    press(&mut rt, "prefs-launch");
    let [Action::Debug(DebugAction::Api { method: "launch", params, .. })] = rt.state.actions.as_slice() else {
        panic!("{:?}", rt.state.actions)
    };
    assert_eq!(params["bundle_id"], json!("com.example.notes"));
}

/// A bool's switch makes its write when pressed, from the value then: a key that went away
/// since the frame was drawn says so instead of writing a stale value.
#[test]
fn a_bool_switch_writes_from_the_value_when_pressed() {
    let mut rt = window(ios);
    rt.poll = None;
    let vip = format!("{}-2-value", stem(&rt, "profile"));
    assert!(info(&rt, &vip).is_some());
    rt.state.debug.prefs.stores[0].entries.retain(|e| e.key != "profile");
    press(&mut rt, &vip);
    assert!(rt.state.actions.is_empty(), "nothing written");
    assert!(rt.state.debug.prefs.error.as_deref().is_some_and(|e| e.contains("no longer")));
}

// ----- #1855: add, delete, edit and the feed ----------------------------------------------------

/// A value the add form takes for each type, the value `prefs_write` gets, and one it refuses.
fn add_cases(ty: &str) -> (&'static str, Value, Option<&'static str>) {
    match ty {
        "string" => (" hi ", json!(" hi "), None),
        "int" => ("7", json!(7), Some("3000000000")),
        "long" => ("3000000000", json!(3_000_000_000i64), Some("4.2")),
        "float" | "double" => ("1.5", json!(1.5), Some("nan")),
        "bool" => ("false", json!(false), Some("no")),
        "string_set" => ("a, b", json!(["a", "b"]), Some("a, a")),
        "date" => ("2026-12-04T08:00:00Z", json!("2026-12-04T08:00:00Z"), Some("tomorrow")),
        "data" => ("aGk=", json!("aGk="), Some("not base64!")),
        "array" => (r#"["x", 2]"#, json!([{"type": "string", "value": "x"}, {"type": "long", "value": 2}]), Some("[null]")),
        "dictionary" => (r#"{"k": true}"#, json!({"k": {"type": "bool", "value": true}}), Some("[1]")),
        other => panic!("no case for {other}"),
    }
}

/// Every type each kind of store offers: the add form writes it typed, and refuses a value that
/// isn't one (a string takes any text), writing nothing and keeping the form open.
#[test]
fn the_add_form_writes_each_type_a_store_holds_and_refuses_a_bad_value() {
    for kind in ["shared_preferences", "datastore", "app_domain", "app_group"] {
        let mut p = Prefs::default();
        p.pick("app".into());
        p.known = store_list(&json!([{"id": "s", "kind": kind, "name": "s"}]));
        for &ty in types_for(kind) {
            p.begin_add("s");
            assert_eq!(p.adding.as_ref().map(|a| a.ty.as_str()), Some(types_for(kind)[0]), "{kind}: the first type");
            if let Some(a) = &mut p.adding {
                a.ty = ty.into();
            }
            p.add_key = TextEdit::new(format!("new_{ty}"));
            let (good, want, bad) = add_cases(ty);
            p.add_value = TextEdit::new(good);
            assert_eq!(p.add(), Ok(Write { store: "s".into(), key: format!("new_{ty}"), ty: ty.into(), value: want }), "{kind} {ty}");
            if let Some(bad) = bad {
                p.add_value = TextEdit::new(bad);
                assert!(p.add().is_err(), "{kind} {ty}: {bad:?} refused");
                assert!(p.adding.is_some(), "the form stays open to fix it");
            }
        }
    }
}

/// The add form's bad value through the window: the error shows and nothing is written; the
/// fixed value is one `prefs_write` of the type picked.
#[test]
fn a_refused_add_says_why_and_writes_nothing() {
    let mut rt = window(android);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), answer);
    rt.state.debug.aim("A", true);
    demo(&mut rt.state.debug, true);
    rt.update(|_, _| {});
    settle(&mut rt);
    press(&mut rt, "prefs-add-shared-prefs-settings-xml");
    press(&mut rt, "prefs-add-type-float");
    rt.state.debug.prefs.add_key = TextEdit::new("ratio");
    rt.state.debug.prefs.add_value = TextEdit::new("lots");
    press(&mut rt, "prefs-add-save");
    let actions = std::mem::take(&mut rt.state.actions);
    assert_eq!(actions, [Action::Debug(DebugAction::PrefsAdd)]);
    assert_eq!(rt.state.debug.perform("A", DebugAction::PrefsAdd), None);
    pump(&mut rt.state);
    assert!(rt.state.debug.prefs.error.as_deref().is_some_and(|e| e.contains("isn't a number")), "{:?}", rt.state.debug.prefs.error);
    assert!(rt.state.debug.prefs.adding.is_some(), "the form stays open");
    assert_eq!(rt.state.debug.prefs.change, None, "nothing was written");
}

/// Delete on Android: the sheet says the app is stopped first; only Yes sends `prefs_delete`,
/// whose answer offers Launch, and the key is gone once the stores are read again.
#[test]
fn an_android_delete_goes_through_the_sheet_and_offers_launch() {
    let mut rt = window(android);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), answer);
    rt.state.debug.aim("A", true);
    demo(&mut rt.state.debug, true);
    rt.update(|_, _| {});
    settle(&mut rt);
    let api = stem(&rt, "api_base");
    press(&mut rt, &format!("{api}-delete"));
    assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, nothing ran");
    assert!(rt.state.palette.pending.as_ref().is_some_and(|t| t.consequence == DELETE_STOPS), "says the app is stopped first");
    press(&mut rt, "tool-confirm-yes");
    let actions = std::mem::take(&mut rt.state.actions);
    let [Action::Debug(delete @ DebugAction::PrefsDelete { store, key })] = actions.as_slice() else { panic!("{actions:?}") };
    assert_eq!((store.as_str(), key.as_str()), ("shared_prefs/settings.xml", "api_base"));
    rt.state.debug.perform("A", delete.clone());
    pump(&mut rt.state);
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert!(change.deleted && change.needs_launch());
    assert!(rt.state.debug.prefs.entry("shared_prefs/settings.xml", "api_base").is_none(), "read again: gone");
    rt.update(|_, _| {});
    settle(&mut rt);
    let line = texts(&rt, "prefs-change-line");
    assert!(line.starts_with("Deleted api_base") && line.matches("was stopped").count() == 1, "says the app was stopped, once: {line}");
    assert!(info(&rt, "prefs-launch").is_some());
}

/// The iOS backend's answers: the app is never touched; `after_relaunch` for a key the app
/// caches (`cached` here).
fn ios_answer(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "prefs_write" | "prefs_delete" => {
            let visible = if p["key"] == "cached" { "after_relaunch" } else { "now" };
            Ok(json!({"store": p["store"], "key": p["key"], "visible": visible, "app": "untouched"}))
        }
        "prefs_read" => Ok(json!([{"store": {"id": "com.example.Shop", "kind": "app_domain", "name": "com.example.Shop"},
            "values": {"api_base": {"type": "string", "value": "https://staging.example.com"}}}])),
        _ => Ok(json!([])),
    }
}

/// Edits `api_base` in place on the window's device to `to` and lets the write land.
fn edit_api_base(rt: &mut rune::Runtime<State>, android: bool, to: &str) {
    rt.update(|_, _| {});
    settle(rt);
    let api = stem(rt, "api_base");
    press(rt, &format!("{api}-value"));
    assert!(info(rt, "pref-edit").is_some(), "a field in place");
    rt.state.debug.prefs.edit = TextEdit::new(to);
    press(rt, "pref-edit-save");
    let actions = std::mem::take(&mut rt.state.actions);
    assert_eq!(actions, [Action::Debug(DebugAction::PrefsCommit)], "android: {android}");
    rt.state.debug.perform("A", DebugAction::PrefsCommit);
    pump(&mut rt.state);
    rt.update(|_, _| {});
    settle(rt);
}

/// An edit on Android stops the running app, so its answer asks for Launch; on iOS the app is
/// untouched and no Launch shows, whether it sees the value now or after it relaunches.
#[test]
fn an_android_edit_needs_a_launch_and_an_ios_edit_does_not() {
    let mut rt = window(android);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), answer);
    rt.state.debug.aim("A", true);
    demo(&mut rt.state.debug, true);
    edit_api_base(&mut rt, true, "https://staging.example.com");
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert!(!change.deleted && change.needs_launch(), "{change:?}");
    assert_eq!(change.bundle, "com.example.shop");
    assert!(rt.state.debug.prefs.editing.is_none(), "the field closes");
    assert!(info(&rt, "prefs-launch").is_some());

    let mut rt = window(ios);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), ios_answer);
    rt.state.debug.aim("A", false);
    demo(&mut rt.state.debug, false);
    edit_api_base(&mut rt, false, "https://staging.example.com");
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert!(!change.needs_launch(), "{change:?}");
    assert_eq!(change.line(), "Wrote api_base: the app sees it now.");
    assert_eq!(texts(&rt, "prefs-change-line"), change.line());
    assert!(info(&rt, "prefs-launch").is_none(), "iOS never stopped the app");
    assert_eq!(
        rt.state.debug.prefs.entry("com.example.Shop", "api_base").map(Entry::shown).as_deref(),
        Some("https://staging.example.com")
    );

    // A key the app caches is seen after a relaunch, which is the user's to do: still no Launch.
    rt.state.debug.perform(
        "A",
        DebugAction::PrefsWrite { store: "com.example.Shop".into(), key: "cached".into(), ty: "string".into(), value: json!("v") },
    );
    pump(&mut rt.state);
    let change = rt.state.debug.prefs.change.clone().expect("the answer");
    assert!(!change.needs_launch() && change.line().contains("after it relaunches"), "{change:?}");
}

/// The iOS demo's app domain after the feed's change: `profile.name` is now Grace.
fn feed_answer(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
    let profile = json!({
        "name": {"type": "string", "value": "Grace"},
        "vip": {"type": "bool", "value": true},
        "limits": {"type": "dictionary", "value": {"daily": {"type": "long", "value": 6}}},
    });
    match method {
        "prefs_watch" => Ok(json!({"cursor": "1:4", "events": [{"store": "com.example.Shop", "key": "profile",
            "old": {"type": "dictionary", "value": {}}, "new": {"type": "dictionary", "value": profile}, "at": "t"}]})),
        "prefs_read" => Ok(json!([{"store": {"id": "com.example.Shop", "kind": "app_domain", "name": "com.example.Shop"}, "values": {
            "api_base": {"type": "string", "value": "https://api.example.com"},
            "profile": {"type": "dictionary", "value": profile},
            "recent_ids": {"type": "array", "value": [{"type": "string", "value": "c3"}]},
        }}])),
        _ => Ok(json!([])),
    }
}

/// A feed change reads the stores again and the new tree replaces the old, with the nodes the
/// user opened still open: the change shows inside them, highlighted.
#[test]
fn a_feed_update_replaces_the_tree_and_keeps_open_nodes_open() {
    let mut rt = window(ios);
    rt.poll = None;
    rt.state.debug.start_with(Arc::new(|| {}), feed_answer);
    rt.state.debug.aim("A", false);
    demo(&mut rt.state.debug, false);
    rt.update(|_, _| {});
    settle(&mut rt);
    let profile = stem(&rt, "profile");
    // `profile`'s keys sorted: limits, name, vip. Open limits too, and recent_ids.
    press(&mut rt, &format!("{profile}-0-toggle"));
    let ids = stem(&rt, "recent_ids");
    press(&mut rt, &format!("{ids}-toggle"));
    assert_eq!(texts(&rt, &format!("{profile}-0-0-value")), "5");
    let open = rt.state.debug.prefs.open.clone();
    assert_eq!(open.len(), 3);

    assert!(rt.state.debug.due("A", 0.0).is_some(), "the watch goes");
    pump(&mut rt.state);
    assert_eq!(rt.state.debug.prefs.cursor.as_deref(), Some("1:4"));
    assert!(rt.state.debug.prefs.is_recent("com.example.Shop", "profile"));
    assert_eq!(rt.state.debug.prefs.open, open, "the open nodes are kept");
    rt.update(|_, _| {});
    settle(&mut rt);
    // The keys moved (fewer of them): the stems are the new tree's.
    let profile = stem(&rt, "profile");
    assert_eq!(texts(&rt, &format!("{profile}-1-value")), "Grace", "the new tree shows");
    assert_eq!(texts(&rt, &format!("{profile}-0-0-value")), "6", "inside the node still open");
    assert!(info(&rt, &format!("{profile}-changed")).is_some(), "highlighted");
    let ids = stem(&rt, "recent_ids");
    assert_eq!(texts(&rt, &format!("{ids}-0-value")), "c3");
    assert!(info(&rt, &format!("{ids}-1")).is_none(), "the old elements are gone");
}

/// Two Android stores the API names "settings" read apart by their kind (#1870).
#[test]
fn store_chips_with_one_name_say_their_kind() {
    let listed = store_list(&json!([
        {"id": "shared_prefs/settings.xml", "kind": "shared_preferences", "name": "settings"},
        {"id": "datastore/settings.preferences_pb", "kind": "datastore", "name": "settings"},
        {"id": "datastore/flags.preferences_pb", "kind": "datastore", "name": "flags"},
    ]));
    let all: Vec<&Store> = listed.iter().collect();
    assert_eq!(chip_labels(&all), ["settings · SharedPreferences", "settings · DataStore", "flags"], "a unique name stays as it is");

    let rt = window(android);
    let xml = info(&rt, "prefs-store-pick-shared-prefs-settings-xml").and_then(|e| e.label).unwrap_or_default();
    let pb = info(&rt, "prefs-store-pick-datastore-settings-preferences-pb").and_then(|e| e.label).unwrap_or_default();
    assert!(xml.starts_with("settings") && pb.starts_with("settings"), "{xml} / {pb}");
    assert_ne!(xml, pb, "the demo's two settings stores have chips told apart");
}

/// While editing, the field is as wide as the value it replaces, not squeezed by Save and Cancel
/// (#1870: 53 pt against a 142 pt column).
#[test]
fn the_edit_field_fills_the_value_column() {
    let mut rt = window(ios);
    rt.poll = None;
    let profile = stem(&rt, "profile");
    let value = info(&rt, &format!("{profile}-1-value")).expect("profile.name").rect;
    press(&mut rt, &format!("{profile}-1-value"));
    let field = info(&rt, "pref-edit").expect("the field").rect;
    assert!(field[2] >= value[2] - 0.5, "field {field:?} against the value column {value:?}");
    let save = info(&rt, "pref-edit-save").expect("Save").rect;
    assert!(save[1] >= field[1] + field[3] - 0.5, "Save {save:?} sits under the field {field:?}");
}

// ----- order and fade (#4178) -------------------------------------------------------------------

/// A `prefs_read` answer: `b` with keys, `a` empty, `c` unreadable, `d` with keys.
fn mixed_read() -> Value {
    json!([
        {"store": {"id": "b", "kind": "datastore", "name": "b"}, "values": {"k": {"type": "string", "value": "v"}}},
        {"store": {"id": "a", "kind": "datastore", "name": "a"}, "values": {}},
        {"store": {"id": "c", "kind": "app_group", "name": "c"}, "error": "permission denied: group container"},
        {"store": {"id": "d", "kind": "datastore", "name": "d"}, "values": {"k": {"type": "bool", "value": true}}},
    ])
}

#[test]
fn stores_rank_by_what_can_be_used_and_the_reason_stays_out_of_the_label() {
    let mut p = Prefs {
        known: store_list(&json!([{"id": "a", "name": "a"}, {"id": "b", "name": "b"}, {"id": "c", "name": "c"}, {"id": "d", "name": "d"}])),
        ..Prefs::default()
    };
    p.stores = stores(&mixed_read());
    let all = p.all_stores();
    assert_eq!(
        all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["b", "d", "a", "c"],
        "keys, then empty, then unreadable; the order within a group kept"
    );
    assert_eq!(
        all.iter().map(|s| (s.rank(), s.rank().faded())).collect::<Vec<_>>(),
        [(Rank::Usable, false), (Rank::Usable, false), (Rank::Empty, true), (Rank::Unreadable, true)]
    );
    let labels = chip_labels(&all);
    assert_eq!(labels, ["b", "d", "a", "c"]);
    assert!(labels.iter().all(|l| !l.contains("permission")), "the reason isn't the label");
}

#[test]
fn a_store_not_read_yet_keeps_its_place_and_a_changed_rank_moves_it() {
    let mut p = Prefs {
        known: store_list(&json!([{"id": "a", "name": "a"}, {"id": "b", "name": "b"}, {"id": "c", "name": "c"}])),
        ..Prefs::default()
    };
    assert_eq!(p.all_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    p.stores = stores(&json!([{"store": {"id": "b", "name": "b"}, "values": {}}]));
    p.store = Some("b".into());
    assert_eq!(p.all_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "c", "b"], "unread ones stay with the usable");
    p.stores = stores(&json!([{"store": {"id": "b", "name": "b"}, "values": {"k": {"type": "bool", "value": true}}}]));
    assert_eq!(p.all_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"], "back among the usable");
    assert_eq!(p.store.as_deref(), Some("b"), "the selection is by id and stays");
}

#[test]
fn the_pane_fades_the_unusable_and_shows_a_reason_only_for_the_chosen_store() {
    let mut p = Prefs {
        known: store_list(&json!([{"id": "a", "name": "a"}, {"id": "b", "name": "b"}, {"id": "c", "name": "c"}])),
        ..Prefs::default()
    };
    p.stores = stores(&json!([
        {"store": {"id": "a", "name": "a"}, "values": {}},
        {"store": {"id": "b", "name": "b"}, "values": {"k": {"type": "bool", "value": true}}},
        {"store": {"id": "c", "name": "c"}, "error": "locked"},
    ]));
    let ids = |p: &Prefs| p.all_stores().iter().map(|s| s.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&p), ["b", "a", "c"]);
    assert_eq!(p.shown_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
    p.store = Some("c".into());
    assert_eq!(p.shown_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["c"]);
}

/// Pin: without any empty or unreadable store the order is the one `prefs_stores` gave.
#[test]
fn the_listed_order_is_kept_when_every_store_is_usable() {
    let p = Prefs {
        known: store_list(&json!([{"id": "z", "name": "z"}, {"id": "m", "name": "m"}, {"id": "a", "name": "a"}])),
        ..Prefs::default()
    };
    assert_eq!(p.all_stores().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["z", "m", "a"]);
}
