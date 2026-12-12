use super::*;

const PHONE: &str = include_str!("../../testdata/input-nodes/getevent-p-touch-node-emulator-5600.txt");
const PHONE_ROT90: &str = include_str!("../../testdata/input-nodes/getevent-p-touch-node-landscape-rot90-emulator-5600.txt");
const FOLD_OPENED: &str = include_str!("../../testdata/input-nodes/getevent-p-all-nodes-opened-emulator-5602.txt");
const FOLD_CLOSED: &str = include_str!("../../testdata/input-nodes/getevent-p-all-nodes-closed-emulator-5602.txt");
const DUMPSYS_OPENED: &str = include_str!("../../testdata/input-nodes/dumpsys-input-devices-opened-emulator-5602.txt");
const DUMPSYS_CLOSED: &str = include_str!("../../testdata/input-nodes/dumpsys-input-devices-closed-emulator-5602.txt");

const TWO_DEVICES: &str = r#"
add device 1: /dev/input/event0
  name:     "gpio-keys"
  events:
    KEY (0001): KEY_BACK          KEY_HOME
add device 2: /dev/input/event3
  name:     "Touchscreen"
  events:
    ABS (0003): 002f  0035  0036  0039
  absinfo:
    002f  : value 0, min 0, max 9, fuzz 0, flat 0, resolution 0
    0035  : value 0, min 0, max 1079, fuzz 0, flat 0, resolution 0
    0036  : value 0, min 0, max 1919, fuzz 0, flat 0, resolution 0
    0039  : value -1, min -1, max 65535, fuzz 0, flat 0, resolution 0
"#;

const PL_FORMAT: &str = r#"
add device 1: /dev/input/event3
  name:     "sec_touchscreen"
  events:
    EV_ABS (0003): ABS_MT_SLOT (002f)    ABS_MT_POSITION_X (0035)
                   ABS_MT_POSITION_Y (0036)    ABS_MT_TRACKING_ID (0039)
  absinfo:
    ABS_MT_SLOT (002f): value 0, min 0, max 9, fuzz 0, flat 0, resolution 0
    ABS_MT_POSITION_X (0035): value 0, min 0, max 1079, fuzz 0, flat 0, resolution 0
    ABS_MT_POSITION_Y (0036): value 0, min 0, max 1919, fuzz 0, flat 0, resolution 0
    ABS_MT_TRACKING_ID (0039): value -1, min -1, max 65535, fuzz 0, flat 0, resolution 0
"#;

const NO_TOUCH: &str = r#"
add device 1: /dev/input/event0
  name:     "gpio-keys"
  events:
    KEY (0001): KEY_BACK          KEY_HOME
add device 2: /dev/input/event1
  name:     "some-accel"
  events:
    ABS (0003): 0000  0001  0002
  absinfo:
    0000  : value 0, min -2048, max 2048, fuzz 0, flat 0, resolution 0
    0001  : value 0, min -2048, max 2048, fuzz 0, flat 0, resolution 0
    0002  : value 0, min -2048, max 2048, fuzz 0, flat 0, resolution 0
"#;

fn axis(min: i64, max: i64) -> Axis {
    Axis { min, max, resolution: Some(0) }
}

fn phone_node() -> InputNode {
    InputNode {
        path: "/dev/input/event1".into(),
        name: "virtio_input_multi_touch_1".into(),
        kind: Kind::Touch,
        x: axis(0, 32767),
        y: axis(0, 32767),
        pressure: Some(axis(0, 1024)),
        distance: None,
        tilt: None,
    }
}

#[test]
fn input_nodes_phone_capture_lists_the_node_for_p_and_lp() {
    // The capture holds `getevent -p` (hex codes) then `getevent -lp` (named codes).
    assert_eq!(parse_touch_nodes(PHONE), vec![phone_node(), phone_node()]);
    assert_eq!(parse_input_nodes(PHONE).touch, Some(phone_node()));
}

#[test]
fn input_nodes_range_does_not_change_with_rotation() {
    assert_eq!(parse_touch_nodes(PHONE_ROT90), vec![phone_node()]);
}

#[test]
fn input_nodes_phone_node_has_no_pen() {
    // Its keys are BTN_TOOL_RUBBER and BTN_STYLUS, but it is a multi-touch node, not a pen.
    assert!(parse_input_nodes(PHONE).pen.is_empty());
}

#[test]
fn input_nodes_hex_and_named_forms_agree() {
    let hex = parse_touch_nodes(TWO_DEVICES);
    let named = parse_touch_nodes(PL_FORMAT);
    assert_eq!((hex.len(), named.len()), (1, 1));
    assert_eq!(hex[0].path, "/dev/input/event3");
    assert_eq!(hex[0].name, "Touchscreen");
    assert_eq!(named[0].name, "sec_touchscreen");
    for n in [&hex[0], &named[0]] {
        assert_eq!((n.x.min, n.x.max, n.y.min, n.y.max), (0, 1079, 0, 1919));
    }
}

#[test]
fn input_nodes_no_touch_and_empty_input() {
    assert!(parse_touch_nodes(NO_TOUCH).is_empty());
    assert_eq!(parse_input_nodes(NO_TOUCH), InputNodes::default());
    assert!(parse_touch_nodes("").is_empty());
}

#[test]
fn input_nodes_a_node_missing_y_is_not_touch() {
    let out = "add device 1: /dev/input/event3\n  name:     \"Bad\"\n  absinfo:\n    0035  : value 0, min 0, max 1079, fuzz 0, flat 0, resolution 0\n";
    assert!(parse_touch_nodes(out).is_empty());
}

#[test]
fn input_nodes_two_touchscreens_are_both_listed() {
    let out = format!(
        "{TWO_DEVICES}add device 3: /dev/input/event4\n  name:     \"Secondary\"\n  absinfo:\n    0035  : value 0, min 0, max 539, fuzz 0, flat 0, resolution 0\n    0036  : value 0, min 0, max 959, fuzz 0, flat 0, resolution 0\n"
    );
    let nodes = parse_touch_nodes(&out);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[1].path, "/dev/input/event4");
    assert_eq!(parse_input_nodes(&out).touch.expect("present").path, "/dev/input/event3");
}

#[test]
fn input_nodes_negative_minimums() {
    let out = "add device 1: /dev/input/event0\n  absinfo:\n    0035  : value 0, min -100, max 8900, fuzz 0, flat 0, resolution 0\n    0036  : value 0, min -200, max 4900, fuzz 0, flat 0, resolution 0\n";
    let nodes = parse_touch_nodes(out);
    assert_eq!((nodes[0].x.min, nodes[0].y.min), (-100, -200));
    assert_eq!(nodes[0].name, "/dev/input/event0");
}

#[test]
fn input_nodes_pen_needs_a_pen_tool_key() {
    let pen = |keys: &str| {
        format!(
            "add device 1: /dev/input/event2\n  name:     \"Pen\"\n  events:\n    KEY (0001): {keys}\n    ABS (0003): ABS_X : value 0, min 0, max 9000, fuzz 0, flat 0, resolution 0\n                ABS_Y : value 0, min 0, max 5000, fuzz 0, flat 0, resolution 0\n                ABS_PRESSURE : value 0, min 0, max 4096, fuzz 0, flat 0, resolution 0\n"
        )
    };
    let found = parse_input_nodes(&pen("BTN_TOOL_PEN  BTN_TOUCH"));
    assert!(found.touch.is_none());
    assert_eq!(found.pen.len(), 1);
    assert_eq!(found.pen[0].kind, Kind::Pen);
    assert_eq!(found.pen[0].pressure.expect("present").max, 4096);
    // The hex form, and a key list that continues on the next line.
    assert_eq!(parse_input_nodes(&pen("0140")).pen.len(), 1);
    let wrapped = pen("KEY_A\n                BTN_TOOL_RUBBER");
    assert_eq!(parse_input_nodes(&wrapped).pen.len(), 1);
    // An accelerometer reports ABS_X and ABS_Y and no pen tool.
    assert!(parse_input_nodes(&pen("BTN_TOUCH")).pen.is_empty());
    assert!(parse_input_nodes(NO_TOUCH).pen.is_empty());
}

#[test]
fn input_nodes_foldable_lists_every_virtio_node() {
    let nodes = parse_touch_nodes(FOLD_OPENED);
    assert_eq!(nodes.len(), 11);
    assert!(nodes.iter().all(|n| (n.x.max, n.y.max) == (32767, 32767)));
    assert_eq!(nodes[6].name, "virtio_input_multi_touch_7");
    assert_eq!(nodes[6].path, "/dev/input/event7");
    assert_eq!(parse_touch_nodes(FOLD_CLOSED), nodes);
}

#[test]
fn input_nodes_dumpsys_says_node_7_is_disabled_open_and_direct_closed() {
    let mode = |dump: &str, name: &str| parse_input_devices(dump).into_iter().find(|d| d.name == name).and_then(|d| d.touch_mode);
    assert_eq!(mode(DUMPSYS_OPENED, "virtio_input_multi_touch_7").as_deref(), Some("DISABLED"));
    assert_eq!(mode(DUMPSYS_CLOSED, "virtio_input_multi_touch_7").as_deref(), Some("DIRECT"));
    for dump in [DUMPSYS_OPENED, DUMPSYS_CLOSED] {
        assert_eq!(mode(dump, "virtio_input_multi_touch_1").as_deref(), Some("DIRECT"));
        // The key-only node has no touch mapper and is not a touch node.
        let gpio = parse_input_devices(dump).into_iter().find(|d| d.name == "gpio-keys").expect("present");
        assert_eq!((gpio.touch_mode, gpio.enabled, gpio.in_reader), (None, Some(true), true));
    }
}

#[test]
fn input_nodes_opened_foldable_picks_the_main_panel() {
    let nodes = parse_touch_nodes(FOLD_OPENED);
    let live = live_touch_node(&nodes, DUMPSYS_OPENED).expect("present");
    assert_eq!(live.name, "virtio_input_multi_touch_1");
    assert_eq!((live.x, live.y), (axis(0, 32767), axis(0, 32767)));
}

#[test]
fn input_nodes_closed_foldable_picks_node_7() {
    let nodes = parse_touch_nodes(FOLD_CLOSED);
    let live = live_touch_node(&nodes, DUMPSYS_CLOSED).expect("present");
    assert_eq!((live.name.as_str(), live.path.as_str()), ("virtio_input_multi_touch_7", "/dev/input/event7"));
}

#[test]
fn input_nodes_the_other_postures_dump_flips_the_pick() {
    // The same getevent output, the other posture's dump: only the dump decides.
    let nodes = parse_touch_nodes(FOLD_OPENED);
    assert_eq!(live_touch_node(&nodes, DUMPSYS_CLOSED).expect("present").name, "virtio_input_multi_touch_7");
    let nodes = parse_touch_nodes(FOLD_CLOSED);
    assert_eq!(live_touch_node(&nodes, DUMPSYS_OPENED).expect("present").name, "virtio_input_multi_touch_1");
}

#[test]
fn input_nodes_without_a_dump_every_node_counts_as_live() {
    let nodes = parse_touch_nodes(PHONE);
    assert_eq!(live_touch_node(&nodes, ""), nodes.last());
    assert!(live_touch_node(&[], DUMPSYS_OPENED).is_none());
}

#[test]
fn input_nodes_a_node_the_event_hub_disabled_is_skipped() {
    let dump = "Event Hub State:\n  Devices:\n    2: Touchscreen\n      Enabled: false\n";
    let nodes = parse_touch_nodes(TWO_DEVICES);
    assert!(live_touch_node(&nodes, dump).is_none());
}
