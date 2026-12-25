//! #4568. Every dump here is a recording in `sim-core/testdata` (the sources are named at each
//! constant); a dump edited from one says so, and the framing lines (`BEGIN`, `END`) are what the
//! shell prints around `dumpsys` in `uiautomator_wire::READ`.

use serde_json::{Value, json};

use super::*;
use crate::android_bars;
use crate::android_press::{self, Blocked};
use crate::uiautomator_wire::{self, StockRead};
use crate::wire::ObserveFrame;

/// `adb shell dumpsys window displays` on the API 36 emulator AVD (720x1280, 320 dpi), no cutout,
/// gesture navigation (sim-core's `safe_area` tests read it too).
const NOCUTOUT: &str = include_str!("../../sim-core/testdata/dumpsys-window-displays-nocutout-api36.txt");
/// The same AVD with a hole-punch cutout, upright and turned a quarter.
const HOLE_R0: &str = include_str!("../../sim-core/testdata/dumpsys-window-displays-hole-r0-api36.txt");
const HOLE_R1: &str = include_str!("../../sim-core/testdata/dumpsys-window-displays-hole-r1-api36.txt");
/// API 36 AVD `am-api36-ga-arm64` (1080x2400), landscape, with a mirror display (id 3, 720x324) beside the default one.
const MIRROR_LANDSCAPE: &str =
    include_str!("../../sim-core/testdata/window-rotation/windowDumps/dumpsys-window-displays-mirror-landscape.txt");
const NOMIRROR_PORTRAIT: &str =
    include_str!("../../sim-core/testdata/window-rotation/windowDumps/dumpsys-window-displays-nomirror-portrait.txt");
/// `READ`'s output on the 720x1280 API 36 emulator the dumps above come from: Settings' search, with a 48 px view in the bar's band.
const SEARCH: &str = include_str!("../testdata/a11y-uiautomator-read-api36-search.txt");
/// `READ`'s whole output, window manager's lines included, on an API 36 google_apis AVD (720x1280)
/// under simee's emulator: Settings' search for `wifi`, its results running under Gboard (0, 674, 720x606).
const KEYBOARD: &str = include_str!("../testdata/a11y-uiautomator-read-api36-keyboard.txt");
/// The Contacts app's new contact with Gboard floating over its fields, API 36.
const FLOATING: &str = include_str!("../testdata/a11y-uiautomator-read-api36-floating-keyboard.txt");

fn whole(api: u32, dump: &str) -> Window {
    Window { api: Some(api), dump: Some(dump.to_owned()) }
}

/// What the shell prints after the uiautomator dump on a device at `api`: the whole dump, or only
/// the lines [`FILTER`] keeps (`filtered`).
fn framed(api: u32, dump: &str, filtered: bool) -> String {
    let body: String = if api < API_FLOOR {
        String::new()
    } else if filtered {
        dump.lines().filter(|l| keeps(l)).map(|l| format!("{l}\n")).collect()
    } else {
        dump.to_owned()
    };
    format!("{BEGIN} sdk={api}\n{body}{END}\n")
}

/// [`FILTER`] as `grep -E` applies it.
fn keeps(line: &str) -> bool {
    let t = line.trim_start_matches(' ');
    t.starts_with("Display: ") || t.starts_with("DisplayFrames ") || t.starts_with("InsetsSource") || t.starts_with("mDisplayCutout=")
}

fn edges(top: i32, bottom: i32, left: i32, right: i32) -> Value {
    json!({"top": top, "bottom": bottom, "left": left, "right": right})
}

fn insets_json(w: &Window, id: i64, size: (i32, i32), rotation: u8) -> Option<Value> {
    display_insets(w, id, size, rotation).map(|i| serde_json::to_value(i).expect("json"))
}

/// The recorded dump with the sources whose line has any of `ids` not visible (what the native
/// reader's `hide` does, in `sim-android`'s `ui_tests.rs`). Edited from the recording, not recorded.
fn hide(dump: &str, ids: &[&str]) -> String {
    let edited: Vec<String> = dump
        .lines()
        .map(|l| {
            if l.contains("InsetsSource") && ids.iter().any(|id| l.contains(id)) {
                l.replace("visible=true", "visible=false")
            } else {
                l.to_owned()
            }
        })
        .collect();
    assert_ne!(edited.join("\n"), dump.trim_end(), "the recorded dump has no source with {ids:?}");
    edited.join("\n")
}

/// The three-button navigation bar the recordings don't have (all are gesture navigation): the
/// nocutout dump's navigation bar's tappable source given the bar's frame. Edited, not recorded.
fn three_button(dump: &str) -> String {
    let edited =
        dump.replace("id=8f190006 type=tappableElement frame=[0,0][0,0]", "id=8f190006 type=tappableElement frame=[0,1232][720,1280]");
    assert_ne!(edited, dump);
    edited
}

// ---- The host parser gives the native reader's insets ---------------------------------------------

/// The expectations are `ui_tests.rs`'s `the_java_server_reads_the_recorded_window_manager_insets`
/// (the `SimeeUiInsetsHarness` output over the same files), copied.
#[test]
fn the_host_reads_the_recorded_dumps_to_the_insets_the_native_reader_pins() {
    let chrome = json!({"visibility": "visible", "status_bar": "visible", "navigation_bar": "visible"});
    let cases = [
        (
            NOCUTOUT,
            (720, 1280, 0),
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(48, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "display_cutout": edges(0, 0, 0, 0), "display_cutout_info": {"classification": "none"},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(48, 64, 0, 0),
                "tappable_element": edges(48, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
        (
            HOLE_R0,
            (720, 1280, 0),
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(136, 48, 0, 0), "stable": edges(136, 48, 0, 0)},
                "display_cutout": edges(136, 0, 0, 0),
                "display_cutout_info": {"classification": "unknown", "bounds": [{"x": 0, "y": 0, "width": 136, "height": 136}]},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(160, 64, 0, 0),
                "tappable_element": edges(136, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
        (
            HOLE_R1,
            (1280, 720, 1),
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(48, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "display_cutout": edges(0, 0, 136, 0),
                "display_cutout_info": {"classification": "unknown", "bounds": [{"x": 0, "y": 584, "width": 136, "height": 136}]},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(48, 64, 0, 0),
                "tappable_element": edges(48, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
    ];
    for (dump, (w, h, r), expected) in cases {
        assert_eq!(insets_json(&whole(36, dump), 0, (w, h), r), Some(expected.clone()), "the whole dump, {w}x{h} r{r}");
        // What the device's `grep` leaves of it reads the same.
        let kept: String = dump.lines().filter(|l| keeps(l)).map(|l| format!("{l}\n")).collect();
        assert_eq!(insets_json(&whole(36, &kept), 0, (w, h), r), Some(expected), "the filtered dump, {w}x{h} r{r}");
    }
}

/// `ui_tests.rs`'s `the_java_server_reads_hidden_bars_from_a_recorded_dump_with_them_hidden`: the
/// same edits (the status bar's sources, then both bars'), the same expectations.
#[test]
fn a_hidden_bar_is_not_in_the_visible_edges_and_stays_in_the_stable_ones() {
    let chrome = |visibility: &str, status: &str, nav: &str| json!({"visibility": visibility, "status_bar": status, "navigation_bar": nav});
    let cases = [
        (
            vec!["id=4c6a"],
            json!({
                "system_bars": {"visible": edges(0, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "mandatory_system_gestures": edges(0, 64, 0, 0),
                "tappable_element": edges(0, 0, 0, 0),
                "system_chrome": chrome("partial", "hidden", "visible"),
            }),
        ),
        (
            vec!["id=4c6a", "id=8f190001", "id=8f190005", "id=8f190006"],
            json!({
                "system_bars": {"visible": edges(0, 0, 0, 0), "stable": edges(48, 48, 0, 0)},
                "mandatory_system_gestures": edges(0, 0, 0, 0),
                "tappable_element": edges(0, 0, 0, 0),
                "system_chrome": chrome("hidden", "hidden", "hidden"),
            }),
        ),
    ];
    for (ids, expected) in cases {
        let got = insets_json(&whole(36, &hide(NOCUTOUT, &ids)), 0, (720, 1280), 0).expect("insets");
        for (field, want) in expected.as_object().expect("object") {
            assert_eq!(&got[field], want, "{ids:?}: {field}");
        }
        // What is hidden for the bars is not for the gesture areas.
        assert_eq!(got["system_gestures"], edges(0, 0, 60, 60), "{ids:?}");
    }
}

#[test]
fn gesture_navigation_has_no_tappable_bottom_and_three_button_has_the_bars_height() {
    let gesture = insets_json(&whole(36, NOCUTOUT), 0, (720, 1280), 0).expect("insets");
    assert_eq!(gesture["tappable_element"], edges(48, 0, 0, 0));
    let buttons = insets_json(&whole(36, &three_button(NOCUTOUT)), 0, (720, 1280), 0).expect("insets");
    assert_eq!(buttons["tappable_element"], edges(48, 48, 0, 0));
}

#[test]
fn a_section_is_read_by_its_display_id_and_a_display_the_dump_lacks_has_none() {
    // The turned default display (2400x1080 r1) and the mirror display (id 3, 720x324) of one recording.
    let w = whole(36, MIRROR_LANDSCAPE);
    assert!(display_insets(&w, 0, (2400, 1080), 1).is_some());
    // The mirror display (id 3) is in the dump with its size and rotation, but has no InsetsSource: no insets.
    assert_eq!(display_insets(&w, 3, (720, 324), 0), None);
    assert_eq!(display_insets(&w, 4, (720, 324), 0), None);
    // Display 0 of the portrait recording is the same panel upright.
    assert!(display_insets(&whole(36, NOMIRROR_PORTRAIT), 0, (1080, 2400), 0).is_some());
}

// ---- A dump that isn't the screen of the frame, or isn't whole -------------------------------------

#[test]
fn a_dump_of_another_rotation_or_size_gives_no_insets() {
    let w = whole(36, NOCUTOUT);
    assert!(display_insets(&w, 0, (720, 1280), 0).is_some());
    assert_eq!(display_insets(&w, 0, (720, 1280), 1), None, "the frame turned, the dump did not");
    assert_eq!(display_insets(&w, 0, (1280, 720), 0), None, "another size");
    // And the other way: the dump is of the turned display.
    let turned = whole(36, MIRROR_LANDSCAPE);
    assert_eq!(display_insets(&turned, 0, (1080, 2400), 0), None, "the frame is upright, the dump (r=1) is not");
    assert_eq!(display_insets(&turned, 0, (2400, 1080), 3), None);
}

#[test]
fn a_section_without_display_frames_cannot_be_told_to_be_the_frames_screen() {
    let stripped: String = NOCUTOUT.lines().filter(|l| !l.trim_start().starts_with("DisplayFrames ")).map(|l| format!("{l}\n")).collect();
    assert_eq!(display_insets(&whole(36, &stripped), 0, (720, 1280), 0), None);
}

#[test]
fn a_missing_or_truncated_dump_gives_none() {
    assert_eq!(display_insets(&Window::default(), 0, (720, 1280), 0), None, "nothing printed");
    assert_eq!(display_insets(&Window { api: Some(36), dump: None }, 0, (720, 1280), 0), None);
    assert_eq!(display_insets(&Window { api: Some(36), dump: Some(String::new()) }, 0, (720, 1280), 0), None);
    // The recording cut short, at every length: without `END` the read has no dump at all.
    for cut in [0, 40, 3_000, NOCUTOUT.len() / 2, NOCUTOUT.len() - 1] {
        let at = NOCUTOUT.floor_char_boundary(cut);
        let text = format!("{BEGIN} sdk=36\n{}", &NOCUTOUT[..at]);
        let split = Window::split(&text);
        assert_eq!(split, Window { api: Some(36), dump: None }, "cut at {cut}");
        assert_eq!(display_insets(&split, 0, (720, 1280), 0), None, "cut at {cut}");
    }
    // Cut before the first marker is done (or before the `sdk=`): nothing known.
    assert_eq!(Window::split("75.24 220.06\nPhysical size: 720x1280\n"), Window::default());
    assert_eq!(Window::split(&format!("{BEGIN} sdk=\n{END}\n")), Window { api: None, dump: None });
}

#[test]
fn below_the_api_floor_there_are_no_insets_and_the_dump_is_not_kept() {
    for api in [26, 28, 29] {
        let split = Window::split(&framed(api, NOCUTOUT, true));
        assert_eq!(split, Window { api: Some(api), dump: None }, "api {api}");
        assert_eq!(display_insets(&split, 0, (720, 1280), 0), None);
        // Even a dump handed over whole (an older reader's) is not judged.
        assert_eq!(display_insets(&whole(api, NOCUTOUT), 0, (720, 1280), 0), None, "api {api}");
    }
    assert!(display_insets(&Window::split(&framed(30, NOCUTOUT, true)), 0, (720, 1280), 0).is_some());
}

// ---- The read ---------------------------------------------------------------------------------------

#[test]
fn the_stock_read_prints_the_filter_and_both_markers() {
    for filter in [FILTER, KEYBOARD_FILTER] {
        assert!(uiautomator_wire::READ.contains(&format!("grep -E '{filter}'")), "{}", uiautomator_wire::READ);
    }
    assert!(uiautomator_wire::READ.contains(BEGIN) && uiautomator_wire::READ.contains(END));
    assert!(uiautomator_wire::READ.contains("-ge 30") && API_FLOOR == 30, "the device's own floor and the host's");
    // The dump comes last: the frame is never later than its insets.
    assert!(uiautomator_wire::READ.find("uiautomator dump").expect("dump") < uiautomator_wire::READ.find("dumpsys").expect("dumpsys"));
}

fn stock_read() -> StockRead {
    StockRead { device: "emulator-5558".into(), epoch: "stock-0001".into(), seq: 3, captured_ns: 77, read_ms: 2024 }
}

fn frame_of(read: &str, window: &str) -> Value {
    uiautomator_wire::observe_frame(&uiautomator_wire::split_read(&format!("{read}{window}")), &stock_read()).expect("a frame")
}

#[test]
fn a_stock_frame_carries_the_insets_of_the_dump_beside_it_and_is_otherwise_as_before() {
    let before = frame_of(SEARCH, "");
    assert!(before["displays"][0].get("insets").is_none());
    let after = frame_of(SEARCH, &framed(36, NOCUTOUT, true));
    let expected = insets_json(&whole(36, NOCUTOUT), 0, (720, 1280), 0).expect("insets");
    assert_eq!(after["displays"][0]["insets"], expected);
    // Nothing else of the frame moved.
    let mut bare = after.clone();
    bare["displays"][0].as_object_mut().expect("display").remove("insets");
    assert_eq!(bare, before);
    // The frame is a valid typed one with them.
    let typed = ObserveFrame::from_value(&after).expect("typed");
    assert_eq!(typed.displays[0].insets.as_ref().map(|i| i.system_bars.visible.top), Some(48));
}

#[test]
fn every_way_the_dump_can_be_unusable_leaves_the_frame_as_it_was() {
    let before = frame_of(SEARCH, "");
    let whole_dump = framed(36, NOCUTOUT, true);
    let cut = whole_dump[..whole_dump.len() / 2].to_owned();
    for (what, window) in [
        ("none", String::new()),
        ("cut short", cut),
        ("below the floor", framed(29, NOCUTOUT, true)),
        ("a refused dump", format!("{BEGIN} sdk=36\nCan't find service: window\n{END}\n")),
        ("garbage", format!("{BEGIN} sdk=36\nInsetsSource id=1 type=statusBars frame=[x\n{END}\n")),
        ("the device turned", framed(36, MIRROR_LANDSCAPE, true)),
    ] {
        assert_eq!(frame_of(SEARCH, &window), before, "{what}");
    }
}

// ---- A stock tap under a bar -----------------------------------------------------------------------

/// The window and key of the first node of class `class` whose box is `b` (x, y, right, bottom).
fn find(frame: &ObserveFrame, class: &str, b: (i32, i32, i32, i32)) -> (i64, String) {
    for w in &frame.windows {
        for n in w.root.iter().flat_map(|r| r.walk()) {
            let is = n.bounds.is_some_and(|n| (n.x, n.y, n.x + n.width, n.y + n.height) == b);
            if is && n.native.get("class").and_then(Value::as_str).is_some_and(|c| c.ends_with(class)) {
                return (w.id, n.key.clone());
            }
        }
    }
    panic!("no {class} at {b:?}");
}

fn tap(read: &str, window: &str, class: &str, b: (i32, i32, i32, i32)) -> Result<(i32, i32), Blocked> {
    let frame = ObserveFrame::from_value(&frame_of(read, window)).expect("typed");
    let (id, key) = find(&frame, class, b);
    android_press::press_point(&frame, id, &key)
}

#[test]
fn a_stock_tap_on_a_node_wholly_under_the_status_bar_is_refused_and_one_clear_of_it_is_not() {
    // The search screen's 720x48 `View` is the status bar's own band; its back button is below it.
    let with = framed(36, NOCUTOUT, true);
    let err = tap(SEARCH, &with, "View", (0, 0, 720, 48)).expect_err("under the bar");
    assert_eq!(err, Blocked::UnderBar { bar: android_bars::Bar::Status, at: (360, 24) });
    // Without the dump the same tap is sent, as before this change.
    assert_eq!(tap(SEARCH, "", "View", (0, 0, 720, 48)), Ok((360, 24)));
    // Clear of the bars, the point is the same with and without insets.
    let clear = tap(SEARCH, &with, "ImageButton", (0, 48, 96, 192));
    assert_eq!(clear, Ok((48, 120)));
    assert_eq!(clear, tap(SEARCH, "", "ImageButton", (0, 48, 96, 192)));
    // A hidden status bar takes no touch.
    assert_eq!(tap(SEARCH, &framed(36, &hide(NOCUTOUT, &["id=4c6a"]), true), "View", (0, 0, 720, 48)), Ok((360, 24)));
}

#[test]
fn a_stock_tap_that_a_three_button_bar_covers_is_refused_and_a_gesture_bar_lets_it_through() {
    // The search screen's last node ends at the screen's foot (0..1280), under both bars' bands.
    let frame = |dump: &str| ObserveFrame::from_value(&frame_of(SEARCH, &framed(36, dump, true))).expect("typed");
    let gesture = frame(NOCUTOUT);
    let buttons = frame(&three_button(NOCUTOUT));
    assert_eq!(gesture.displays[0].insets.as_ref().map(|i| i.tappable_element.bottom), Some(0));
    assert_eq!(buttons.displays[0].insets.as_ref().map(|i| i.tappable_element.bottom), Some(48));
    // Both judge a node in the bottom band on the stock frame the way `android_bars` does for the native one.
    let insets = buttons.displays[0].insets.as_ref().expect("insets");
    let wholly = crate::Bounds { x: 0, y: 1240, width: 720, height: 40 };
    assert_eq!(android_bars::resolve(insets, 1280, wholly, (360, 1260)), android_bars::Decision::Refuse(android_bars::Bar::Navigation));
    let insets = gesture.displays[0].insets.as_ref().expect("insets");
    assert_eq!(android_bars::resolve(insets, 1280, wholly, (360, 1260)), android_bars::Decision::Proceed((360, 1260)));
}

// ---- A stock tap over the keyboard (#4502) -----------------------------------------------------------

/// The recorded read with the keyboard's source changed by `edit`. Edited from the recording.
fn edited_ime(edit: impl Fn(&str) -> String) -> String {
    KEYBOARD.lines().map(|l| if l.contains(" type=ime ") { edit(l) } else { l.to_owned() } + "\n").collect()
}

fn keyboards(read: &str) -> Vec<crate::Bounds> {
    let frame = ObserveFrame::from_value(&frame_of(read, "")).expect("typed");
    frame.windows.iter().filter(|w| w.kind == "keyboard").map(|w| w.bounds).collect()
}

#[test]
fn a_stock_frame_lists_the_keyboard_on_top_where_the_window_manager_has_it() {
    let shown = frame_of(KEYBOARD, "");
    let keyboard = &shown["windows"][0];
    assert_eq!((&keyboard["kind"], &keyboard["bounds"]), (&json!("keyboard"), &json!({"x": 0, "y": 674, "width": 720, "height": 606})));
    assert_eq!((&keyboard["root"], &keyboard["active"], &keyboard["focused"]), (&Value::Null, &json!(false), &json!(false)));
    // The app stays the window in use, and nothing else of the frame moves when the keyboard hides.
    let hidden = frame_of(&edited_ime(|l| l.replace("visible=true", "visible=false")), "");
    let mut without = shown.clone();
    without["windows"].as_array_mut().expect("windows").remove(0);
    assert_eq!(without, hidden);
    assert_eq!(shown["focus"]["window"], shown["windows"][1]["id"]);
    // Its id is its own and stays from one read to the next.
    assert_ne!(keyboard["id"], shown["windows"][1]["id"]);
    assert_eq!(keyboard["id"], frame_of(KEYBOARD, "")["windows"][0]["id"]);
}

#[test]
fn no_keyboard_is_listed_when_it_is_hidden_takes_no_room_or_the_dump_cannot_say() {
    assert_eq!(keyboards(KEYBOARD).len(), 1);
    // API 30's name for the source.
    assert_eq!(keyboards(&edited_ime(|l| l.replace("type=ime", "type=ITYPE_IME"))).len(), 1);
    // A floating keyboard's source, a line at the foot, with nothing said of its window.
    assert!(keyboards(&edited_ime(|l| l.replace("[0,674][720,1280]", "[0,1280][720,1280]"))).is_empty(), "no region");
    assert!(keyboards(&edited_ime(|_| String::new())).is_empty(), "no source");
    assert!(keyboards(&KEYBOARD.replace("sdk=36", "sdk=29")).is_empty(), "below the floor");
    assert!(keyboards(&KEYBOARD.replace(END, "")).is_empty(), "cut short");
    assert!(keyboards(&KEYBOARD.replace("DisplayFrames w=720 h=1280 r=0", "DisplayFrames w=1280 h=720 r=1")).is_empty(), "turned");
}

#[test]
fn a_stock_tap_keeps_off_the_keyboard() {
    // The list runs from 194 to the screen's foot: its middle (737) is a key, the part above the keyboard isn't.
    assert_eq!(tap(KEYBOARD, "", "RecyclerView", (0, 194, 720, 1280)), Ok((360, 434)));
    // A row wholly under it is refused by name, not typed on; one clear of it is tapped where it was.
    let Err(Blocked::Covered(cover)) = tap(KEYBOARD, "", "LinearLayout", (0, 701, 720, 870)) else { panic!("a key would take the tap") };
    assert_eq!(cover.kind, "keyboard");
    assert_eq!(tap(KEYBOARD, "", "LinearLayout", (0, 363, 720, 532)), Ok((360, 447)));
}

/// #4735: Gboard floating at [202,636][697,1104], with the strip of the navigation bar it draws.
/// The native reader gave the window this same box on that screen.
#[test]
fn a_floating_keyboard_is_the_box_around_what_takes_touches_in_its_window() {
    let floating = crate::Bounds { x: 0, y: 636, width: 720, height: 644 };
    assert_eq!(keyboards(FLOATING), [floating]);
    // A field under it is refused by name, and the Save label above it is tapped in its middle.
    let Err(Blocked::Covered(cover)) = tap(FLOATING, "", "EditText", (96, 803, 624, 920)) else { panic!("a key would take the tap") };
    assert_eq!(cover.kind, "keyboard");
    assert_eq!(tap(FLOATING, "", "TextView", (504, 92, 568, 132)), Ok((536, 112)));
    let region = "touchable region=SkRegion((202,636,697,1104)(0,1232,720,1280))";
    assert_eq!(FLOATING.matches(region).count(), 1);
    let with = |new: &str| keyboards(&FLOATING.replace(region, new));
    assert_eq!(with("touchable region=SkRegion((202,636,697,1104))"), [crate::Bounds { x: 202, y: 636, width: 495, height: 468 }]);
    for none in ["touchable region=SkRegion()", "touchable region=SkRegion((1,2,3))", "touchable region=SkRegion((0,1300,720,1400))", ""] {
        assert!(with(none).is_empty(), "{none:?}");
    }
    assert!(keyboards(&FLOATING.replace("    mDisplayId=0 mSession", "    mDisplayId=2 mSession")).is_empty(), "on another display");
    let hidden = |l: &str| if l.contains(" type=ime ") { l.replace("visible=true", "visible=false") } else { l.to_owned() } + "\n";
    assert!(keyboards(&FLOATING.lines().map(hidden).collect::<String>()).is_empty(), "hidden");
    // A docked keyboard's box is its source's, whatever its window's region is.
    let docked = KEYBOARD.replace(END, &format!("    mDisplayId=0 mSession=Session{{1}}\n    {region}\n{END}"));
    assert_eq!(keyboards(&docked), keyboards(KEYBOARD));
}

/// `READ` run by a shell with the device's commands standing in (functions printing the recorded
/// output): its quoting, the markers, the API test and the `grep` as a device's shell gives them.
#[cfg(unix)]
#[test]
fn the_read_runs_in_a_shell_and_splits_into_the_dump_and_the_window_managers_lines() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("simee-read-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let (read, dump) = (dir.join("read.txt"), dir.join("displays.txt"));
    std::fs::write(&read, SEARCH.replace("75.24 220.06\nPhysical size: 720x1280\nPhysical density: 320\n", "")).expect("read");
    std::fs::write(&dump, NOCUTOUT).expect("dump");
    for (api, has_dump) in [("36", true), ("30", true), ("29", false), ("", false)] {
        let script = format!(
            "cat() {{ echo '75.24 220.06'; }}; wm() {{ [ \"$1\" = size ] && echo 'Physical size: 720x1280' || echo 'Physical density: 320'; }}; \
             uiautomator() {{ command cat '{}'; }}; getprop() {{ echo '{api}'; }}; dumpsys() {{ command cat '{}'; }}; {}",
            read.display(),
            dump.display(),
            uiautomator_wire::READ
        );
        let out = Command::new("sh").arg("-c").arg(&script).output().expect("sh");
        let text = String::from_utf8(out.stdout).expect("utf-8");
        let printed = uiautomator_wire::split_read(&text);
        assert_eq!(printed.window.api, api.parse().ok(), "api {api:?}");
        assert_eq!(printed.window.dump.is_some(), has_dump, "api {api:?}");
        assert_eq!(printed.size, Some((720, 1280)));
        assert!(
            printed.xml.starts_with("<?xml") && !printed.xml.contains(BEGIN),
            "the dump is the dump: {:?}",
            &printed.xml[..40.min(printed.xml.len())]
        );
        let frame = uiautomator_wire::observe_frame(&printed, &stock_read()).expect("a frame");
        assert_eq!(frame["displays"][0].get("insets").is_some(), has_dump, "api {api:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
