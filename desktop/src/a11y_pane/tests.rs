//! The Accessibility pane's headless view tests (#671): the tree, search and Pick on both
//! platforms' demo frames, the outline over the screen, and the `observe` read.

use super::*;
use crate::registry::testing::{info, press, settle, typed, window};
use sim_core::a11y::wire::Frame;

fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
    info(rt, key).and_then(|e| e.text).unwrap_or_default()
}

fn ios(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Accessibility, false, true);
}

fn android(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Accessibility, true, false);
}

/// The tree's titles, top to bottom.
fn titles(rt: &rune::Runtime<State>) -> Vec<String> {
    (0..).map_while(|n| info(rt, &format!("a11y-title-{n}")).map(|e| e.text.unwrap_or_default())).collect()
}

#[test]
fn the_tree_shows_on_both_platforms() {
    for scene in [ios as fn(&mut State), android] {
        let rt = window(scene);
        assert!(info(&rt, "panel-accessibility").is_some());
        assert!(info(&rt, "sidebar-tab-accessibility").is_some(), "a tab in the inspector");
        let t = titles(&rt);
        assert_eq!(t.len(), 8, "{t:?}");
        assert_eq!(t[0], "application \"Settings\"");
        assert!(t[1].starts_with("heading \"Settings\""), "{t:?}");
        assert!(t.iter().any(|r| r.starts_with("switch \"Airplane mode\"")), "{t:?}");
        assert!(texts(&rt, "a11y-summary").starts_with("8 nodes in 1 window"), "{}", texts(&rt, "a11y-summary"));
        assert!(info(&rt, "a11y-hint").is_some(), "nothing selected yet");
        assert!(info(&rt, "a11y-outline").is_none(), "no outline without a selection");
    }
    let rt = window(android);
    assert!(titles(&rt).iter().any(|r| r.contains("#com.android.settings:id/wifi")), "{:?}", titles(&rt));
}

#[test]
fn a_row_press_selects_it_and_shows_its_properties_and_outline() {
    let mut rt = window(ios);
    let wifi = titles(&rt).iter().position(|r| r.contains("Wi-Fi")).expect("a Wi-Fi row");
    press(&mut rt, &format!("a11y-row-{wifi}"));
    assert!(texts(&rt, "a11y-crumbs").ends_with("› list_item \"Wi-Fi\""), "{}", texts(&rt, "a11y-crumbs"));
    assert!(info(&rt, "a11y-prop-label").is_some() && info(&rt, "a11y-prop-identifier").is_some());
    assert!(info(&rt, "a11y-prop-hint").is_none(), "an unfilled field is left out");
    let screen = info(&rt, "device-screen").expect("the screen").rect;
    let outline = info(&rt, "a11y-outline").expect("the selected row outlined").rect;
    assert!(outline[0] >= screen[0] - 0.5 && outline[0] + outline[2] <= screen[0] + screen[2] + 0.5, "{outline:?} in {screen:?}");
    // Wi-Fi's box starts 24% down the screen.
    let at = (outline[1] - screen[1]) / screen[3];
    assert!((at - 0.24).abs() < 0.01, "{at}");
}

#[test]
fn folding_hides_children_and_unfolding_shows_them() {
    let mut rt = window(ios);
    let list = titles(&rt).iter().position(|r| r.starts_with("list")).expect("the list row");
    press(&mut rt, &format!("a11y-fold-{list}"));
    assert_eq!(titles(&rt).len(), 4, "{:?}", titles(&rt));
    press(&mut rt, &format!("a11y-fold-{list}"));
    assert_eq!(titles(&rt).len(), 8);
}

#[test]
fn typing_a_search_shows_the_matches_and_selects_the_first() {
    for scene in [ios as fn(&mut State), android] {
        let mut rt = window(scene);
        press(&mut rt, "a11y-search");
        typed(&mut rt, "bluetooth");
        let t = titles(&rt);
        assert_eq!(t.len(), 3, "the match and its ancestors: {t:?}");
        assert!(t[2].starts_with("list_item \"Bluetooth\""), "{t:?}");
        assert!(rt.state.debug.a11y.model.rows()[2].selected, "the first match is selected");
        assert!(texts(&rt, "a11y-crumbs").ends_with("\"Bluetooth\""));
    }
    let rt = window(search_scene);
    assert!(titles(&rt).iter().any(|r| r.contains("Wi-Fi")), "{:?}", titles(&rt));
    assert!(!titles(&rt).iter().any(|r| r.contains("Airplane")), "{:?}", titles(&rt));
    let mut rt = window(ios);
    press(&mut rt, "a11y-search");
    typed(&mut rt, "nothing like it");
    assert!(info(&rt, "a11y-no-rows").is_some());
}

/// The screen-relative point of a fraction of the screen.
fn on_screen(rt: &rune::Runtime<State>, fx: f32, fy: f32) -> (f32, f32) {
    let r = info(rt, "device-screen").expect("the screen").rect;
    (r[0] + r[2] * fx, r[1] + r[3] * fy)
}

#[test]
fn pick_selects_the_element_under_the_pointer_and_touches_nothing() {
    for scene in [ios as fn(&mut State), android] {
        let mut rt = window(scene);
        press(&mut rt, "a11y-pick");
        assert!(rt.state.debug.a11y.pick && picking(&rt.state));
        assert!(info(&rt, "a11y-picking").is_some());
        // Hover outlines, without selecting.
        let (x, y) = on_screen(&rt, 0.5, 0.24 + 0.075 * 2.5);
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert!(info(&rt, "a11y-outline").is_some(), "the hovered switch is outlined");
        assert_eq!(rt.state.debug.a11y.model.selected(), None);
        rt.state.inputs.clear();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert!(rt.state.inputs.is_empty(), "Pick sends the device no touch: {:?}", rt.state.inputs.len());
        assert!(!rt.state.debug.a11y.pick, "a pick ends Pick");
        assert!(texts(&rt, "a11y-crumbs").ends_with("switch \"Airplane mode\""), "{}", texts(&rt, "a11y-crumbs"));
        let row = titles(&rt).iter().position(|r| r.starts_with("switch")).expect("the switch row");
        assert!(rt.state.debug.a11y.model.rows()[row].selected);
    }
}

#[test]
fn pick_scales_device_pixels_to_a_screen_drawn_at_another_size() {
    // emu streams a large panel downscaled: the frame's display is twice the shown screen.
    let mut rt = window(android);
    let udid = rt.state.selected.clone().expect("a device");
    let (w, h) = rt.state.screen_size();
    let frame = demo_frame(true, &udid, 2 * w as i32, 2 * h as i32);
    rt.update(|s, _| s.debug.a11y.took(&udid, &serde_json::to_value(&frame).unwrap()));
    press(&mut rt, "a11y-pick");
    let (x, y) = on_screen(&rt, 0.5, 0.24 + 0.075 * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert!(texts(&rt, "a11y-crumbs").ends_with("list_item \"Wi-Fi\""), "{}", texts(&rt, "a11y-crumbs"));
}

#[test]
fn without_the_pane_pick_takes_nothing_and_draws_nothing() {
    let mut rt = window(ios);
    press(&mut rt, "a11y-pick");
    rt.update(|s, _| {
        s.prefs.current.pane = Some(PaneId::Logs);
        s.debug.pane = Some(PaneId::Logs);
    });
    settle(&mut rt);
    assert!(!picking(&rt.state), "Pick is the pane's only while it shows");
    assert!(info(&rt, "a11y-outline").is_none());
}

#[test]
fn reading_asks_observe_and_drops_another_devices_answer() {
    let mut i = Inspector::default();
    let frame = |d: &str| serde_json::to_value(demo_frame(false, d, 100, 200)).unwrap();
    i.took("A", &frame("A"));
    assert_eq!(i.device.as_deref(), Some("A"));
    i.model.select(i.model.rows().get(2).map(|r| r.key.clone()).as_deref());
    assert!(i.model.selected().is_some());
    // The same device's next frame keeps the selection by key; another device's starts over.
    i.took("A", &frame("A"));
    assert!(i.model.selected().is_some());
    i.took("B", &frame("B"));
    assert!(i.model.selected().is_none());
    i.failed("B", "observe: unsupported".into());
    assert_eq!(i.error.as_deref(), Some("observe: unsupported"));
    i.took("B", &json!({"not": "a frame"}));
    assert!(i.error.as_deref().is_some_and(|e| e.contains("can't read")), "{:?}", i.error);
    assert!(i.model.frame().is_some(), "a bad answer keeps the last frame");
    i.search = TextEdit::new("wifi");
    i.clear();
    assert!(i.model.frame().is_none() && i.device.is_none());
    assert_eq!(i.search.text, "wifi", "the search outlives a device switch");
}

#[test]
fn an_error_says_so_in_the_pane() {
    let rt = window(|s| {
        ios(s);
        s.debug.a11y.clear();
        let udid = s.selected.clone().unwrap();
        s.debug.a11y.failed(&udid, "observe: the accessibility helper isn't running".into());
    });
    assert!(texts(&rt, "a11y-error").contains("isn't running"));
    assert_eq!(texts(&rt, "a11y-empty"), "No tree read yet: Reload to try again.");
}

/// A read that never reaches the worker's lane says so, rather than "Reading…" with nothing out.
#[test]
fn a_read_that_is_never_queued_says_so_not_reading_forever() {
    let rt = window(|s| {
        ios(s);
        s.debug.a11y.clear();
        let udid = s.selected.clone().unwrap();
        s.debug.reload(&udid);
    });
    assert!(!rt.state.debug.a11y.reading, "no read is out");
    assert!(texts(&rt, "a11y-error").contains("isn't running"), "{}", texts(&rt, "a11y-error"));
    assert_eq!(texts(&rt, "a11y-empty"), "No tree read yet: Reload to try again.");
}

/// No read out and no error: the pane doesn't claim to be reading.
#[test]
fn with_no_read_out_the_pane_does_not_say_reading() {
    let rt = window(|s| {
        ios(s);
        s.debug.a11y.clear();
    });
    assert_eq!(texts(&rt, "a11y-empty"), "No tree read yet: Reload to try again.");
}

/// Another device's failed read never shows on the stage device's pane.
#[test]
fn another_devices_error_does_not_show_on_this_device() {
    let rt = window(|s| {
        ios(s);
        s.debug.a11y.clear();
        s.debug.a11y.reading = true;
        s.debug.a11y.failed("an-earlier-device", "observe: timed out".into());
        s.debug.a11y.reading = true;
    });
    assert!(info(&rt, "a11y-error").is_none(), "{}", texts(&rt, "a11y-error"));
    assert_eq!(texts(&rt, "a11y-empty"), "Reading the accessibility tree…");
}

#[test]
fn the_pick_scene_outlines_the_hovered_switch() {
    let rt = window(pick_scene);
    assert!(info(&rt, "a11y-outline").is_some());
    assert!(texts(&rt, "a11y-crumbs").ends_with("\"Bluetooth\""));
}

#[test]
fn a_pick_clears_a_search_so_the_picked_row_shows() {
    let mut rt = window(search_scene);
    press(&mut rt, "a11y-pick");
    let (x, y) = on_screen(&rt, 0.5, 0.24 + 0.075 * 2.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.debug.a11y.search.text, "");
    let row = titles(&rt).iter().position(|r| r.starts_with("switch")).expect("the picked switch's row shows");
    assert!(rt.state.debug.a11y.model.rows()[row].selected);
}

// ----- following the device's `watch` feed (#4019) ----------------------------------------------

/// The demo frame as read number `seq`, its Wi-Fi row labeled `wifi`.
fn read(device: &str, seq: u64, wifi: &str) -> Value {
    let mut v = serde_json::to_value(demo_frame(false, device, 100, 200)).unwrap();
    v["seq"] = json!(seq);
    v["windows"][0]["root"]["children"][2]["children"][0]["label"] = json!(wifi);
    v
}

/// What `watch` answers a join: the whole frame and the feed's cursor.
fn joined(frame: &Value) -> Value {
    json!({"cursor": "1:0", "frames": [frame]})
}

/// What `watch` answers a poll after `from`: the diff to `to`.
fn changed(from: &Value, to: &Value, cursor: &str) -> Value {
    let diff = Frame::new(from).unwrap().diff(&Frame::new(to).unwrap());
    json!({"cursor": cursor, "frames": [serde_json::to_value(diff).unwrap()]})
}

fn labels(i: &Inspector) -> Vec<String> {
    i.model.rows().into_iter().map(|r| r.title).collect()
}

#[test]
fn a_new_frame_replaces_the_tree_with_no_press() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 2, "Safari"));
    let mut i = Inspector::default();
    i.took("A", &joined(&a));
    assert!(labels(&i).iter().any(|t| t.contains("Wi-Fi")));
    assert_eq!(i.cursor.as_deref(), Some("1:0"));
    i.took("A", &changed(&a, &b, "1:1"));
    let t = labels(&i);
    assert!(t.iter().any(|t| t.contains("Safari")) && !t.iter().any(|t| t.contains("Wi-Fi")), "{t:?}");
    assert_eq!(i.cursor.as_deref(), Some("1:1"));
    assert!(!i.stale);
    // A poll that found nothing changes nothing.
    i.took("A", &json!({"cursor": "1:1", "frames": []}));
    assert!(labels(&i).iter().any(|t| t.contains("Safari")));
}

#[test]
fn the_selection_and_search_survive_a_frame_that_keeps_their_element() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 2, "Wi-Fi 2"));
    let mut i = Inspector::default();
    i.took("A", &joined(&a));
    let key = |i: &Inspector, what: &str| i.model.rows().into_iter().find(|r| r.title.contains(what)).expect(what).key;
    let (item, list) = (key(&i, "Bluetooth"), key(&i, "list"));
    i.model.select(Some(&item));
    i.model.toggle(&list);
    i.search = TextEdit::new("bluetooth");
    i.sync_query();
    i.took("A", &changed(&a, &b, "1:1"));
    assert_eq!(i.model.selected(), Some(item.as_str()));
    assert_eq!(i.model.query(), "bluetooth");
    assert!(i.model.is_collapsed(&list), "an open row stays as it was");
    // The element going away takes its selection with it.
    let mut gone = read("A", 3, "Wi-Fi 2");
    gone["windows"][0]["root"]["children"][2]["children"] = json!([]);
    i.search = TextEdit::default();
    i.sync_query();
    i.took("A", &changed(&b, &gone, "1:2"));
    assert_eq!(i.model.selected(), None);
}

#[test]
fn pick_holds_the_tree_still_until_one_press_goes_on() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 2, "Safari"));
    let mut i = Inspector::default();
    i.took("A", &joined(&a));
    i.pick = true;
    i.took("A", &changed(&a, &b, "1:1"));
    assert!(i.stale);
    assert!(labels(&i).iter().any(|t| t.contains("Wi-Fi")), "still the tree that was picked from");
    assert_eq!(i.cursor.as_deref(), Some("1:1"), "the feed goes on");
    i.resume();
    assert!(!i.stale);
    assert!(labels(&i).iter().any(|t| t.contains("Safari")));
}

#[test]
fn the_paused_mark_shows_and_its_press_resumes() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 2, "Safari"));
    let mut rt = window(|s| {
        ios(s);
        s.debug.a11y.clear();
        let udid = s.selected.clone().unwrap();
        let (a, b) = (read(&udid, 1, "Wi-Fi"), read(&udid, 2, "Safari"));
        s.debug.a11y.took(&udid, &joined(&a));
        s.debug.a11y.pick = true;
        s.debug.a11y.took(&udid, &changed(&a, &b, "1:1"));
    });
    let _ = (a, b);
    assert_eq!(texts(&rt, "a11y-paused-text"), "Paused, screen changed");
    press(&mut rt, "a11y-resume");
    settle(&mut rt);
    assert!(info(&rt, "a11y-paused").is_none());
    assert!(titles(&rt).iter().any(|t| t.contains("Safari")), "{:?}", titles(&rt));
}

#[test]
fn a_diff_that_does_not_fit_starts_the_feed_over() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 5, "Safari"));
    let mut i = Inspector { following: true, ..Inspector::default() };
    i.took("A", &joined(&a));
    let mut skipped = changed(&a, &b, "1:9");
    skipped["frames"][0]["base_seq"] = json!(4);
    i.took("A", &skipped);
    assert_eq!(i.cursor, None, "the next poll joins again");
    assert!(i.following && i.error.is_none());
}

#[test]
fn a_feed_that_ended_with_an_error_says_so_and_stops_following() {
    let mut i = Inspector { following: true, ..Inspector::default() };
    i.took("A", &json!({"cursor": "1:3", "frames": [], "ended": true, "error": "the UI server closed"}));
    assert_eq!(i.error_on(Some("A")), Some("the UI server closed"));
    assert!(!i.following);
}

#[test]
fn a_reset_answer_replaces_the_tree_and_keeps_the_selection_by_key() {
    let (a, b) = (read("A", 1, "Wi-Fi"), read("A", 7, "Safari"));
    let mut i = Inspector::default();
    i.took("A", &joined(&a));
    let key = i.model.rows().into_iter().find(|r| r.title.contains("Bluetooth")).expect("row").key;
    i.model.select(Some(&key));
    i.took("A", &json!({"cursor": "2:0", "reset": true, "frames": [b]}));
    let t = labels(&i);
    assert!(t.iter().any(|t| t.contains("Safari")) && !t.iter().any(|t| t.contains("Wi-Fi")), "{t:?}");
    assert_eq!(i.model.selected(), Some(key.as_str()));
    assert_eq!(i.cursor.as_deref(), Some("2:0"));
}
