use super::*;
use crate::input_nodes::parse_input_nodes;

const PHONE: Geometry = Geometry { x_range: (0, 1079), y_range: (0, 2339), width: 1080, height: 2340, rotation: 0 };

// Literal paths: ci-scope reads an include_str! to scope CI, and it can't follow a macro.
const TAP_05: &str = include_str!("../../testdata/getevent-pen/tap-stylus-pressure-0.5-getevent-lt-emulator-5610.txt");
const TAP_02: &str = include_str!("../../testdata/getevent-pen/tap-stylus-pressure-0.2-getevent-lt-emulator-5610.txt");
const TAP_02_LP: &str = include_str!("../../testdata/getevent-pen/tap-stylus-pressure-0.2-getevent-lp-during-emulator-5610.txt");
const ERASER: &str = include_str!("../../testdata/getevent-pen/tap-eraser-pressure-0.5-getevent-lt-emulator-5610.txt");
const SWIPE: &str = include_str!("../../testdata/getevent-pen/swipe-stylus-pressure-0.6-getevent-lt-emulator-5610.txt");
const HOVER: &str = include_str!("../../testdata/getevent-pen/hover-stylus-getevent-lt-emulator-5610.txt");
const HOVER_ERASER_MT: &str = include_str!("../../testdata/getevent-pen/hover-eraser-multitouch-sendevent-getevent-lt-emulator-5610.txt");
const TILT_45_30: &str = include_str!("../../testdata/getevent-pen/tap-stylus-tilt-45deg-orientation-30deg-getevent-lt-emulator-5610.txt");
const TILT_30_M90: &str =
    include_str!("../../testdata/getevent-pen/tap-stylus-tilt-30deg-orientation-minus90deg-getevent-lt-emulator-5610.txt");
const TILT_BOTH: &str =
    include_str!("../../testdata/getevent-pen/tap-stylus-tilt-45deg-orientation-0-barrel-both-getevent-lt-emulator-5610.txt");
const BARREL_PRIMARY: &str = include_str!("../../testdata/getevent-pen/tap-stylus-barrel-primary-getevent-lt-emulator-5610.txt");
const BARREL_SECONDARY: &str = include_str!("../../testdata/getevent-pen/tap-stylus-barrel-secondary-getevent-lt-emulator-5610.txt");
const SWIPE_TILT: &str =
    include_str!("../../testdata/getevent-pen/swipe-stylus-tilt-45deg-orientation-30deg-barrel-primary-getevent-lt-emulator-5610.txt");
const HOTPLUG: &str = include_str!("../../testdata/getevent-pen/pen-hotplug-add-remove-getevent-lt-all-nodes-emulator-5610.txt");
const PRESENT: &str = include_str!("../../testdata/getevent-pen/pen-present-during-uinput-stroke-getevent-lp-emulator-5610.txt");
const VARYING: &str = include_str!("../../testdata/getevent-pen/stroke-varying-pressure-getevent-lt-emulator-5610.txt");
const VARYING_LP: &str = include_str!("../../testdata/getevent-pen/stroke-varying-pressure-getevent-lp-during-emulator-5610.txt");
const STROKE_5S: &str = include_str!("../../testdata/getevent-pen/stroke-5s-getevent-lt-api37.txt");
const STROKE_21S: &str = include_str!("../../testdata/getevent-pen/stroke-21s-getevent-lt-api37.txt");
const STROKE_22S: &str = include_str!("../../testdata/getevent-pen/stroke-22s-getevent-lt-api37.txt");
const STROKE_22_5S: &str = include_str!("../../testdata/getevent-pen/stroke-22-5s-getevent-lt-api37.txt");

fn phases(samples: &[PenSample]) -> Vec<PenPhase> {
    samples.iter().map(|s| s.phase).collect()
}

fn degrees(radians: f64) -> f64 {
    radians.to_degrees()
}

fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!((actual - expected).abs() <= tolerance, "{actual} is not within {tolerance} of {expected}");
}

#[test]
fn a_stylus_tap_reads_pressure_and_position_and_ends_at_the_same_place() {
    let samples = read(TAP_05, &PHONE);
    assert_eq!(phases(&samples), [PenPhase::Down, PenPhase::Up]);
    assert_eq!((samples[0].x, samples[0].y), (540.0, 1170.0));
    near(samples[0].pressure, 0x800 as f64 / 4095.0, 1e-9);
    assert!(!samples[0].eraser);
    assert_eq!(samples[0].buttons, Buttons::default());
    assert_eq!((samples[0].t_ms, samples[1].t_ms), (86281, 86326));
    // The release frame zeroes ABS_PRESSURE; the Up keeps the contact's pressure.
    assert_eq!(samples[1].pressure, samples[0].pressure);
    assert_eq!((samples[1].x, samples[1].y), (540.0, 1170.0));
}

#[test]
fn the_low_pressure_tap_reads_00000333() {
    let samples = read(TAP_02, &PHONE);
    near(samples[0].pressure, 0x333 as f64 / 4095.0, 1e-9);
}

#[test]
fn the_eraser_is_btn_tool_rubber() {
    let samples = read(ERASER, &PHONE);
    assert_eq!(phases(&samples), [PenPhase::Down, PenPhase::Up]);
    assert!(samples.iter().all(|s| s.eraser));
    near(samples[0].pressure, 0x800 as f64 / 4095.0, 1e-9);
}

#[test]
fn a_swipe_starts_at_y_00000578_and_moves() {
    let samples = read(SWIPE, &PHONE);
    assert_eq!(samples[0].phase, PenPhase::Down);
    assert_eq!(samples[0].y, 1400.0);
    assert_eq!(samples.last().expect("a sample").phase, PenPhase::Up);
    assert!(samples.iter().filter(|s| s.phase == PenPhase::Move).count() > 1);
    assert!(samples.iter().map(|s| s.y as i64).collect::<std::collections::BTreeSet<_>>().len() > 1);
    near(samples[0].pressure, 0x999 as f64 / 4095.0, 1e-9);
}

#[test]
fn hover_reports_distance_without_touching() {
    let samples = read(HOVER, &PHONE);
    assert!(samples.len() > 3);
    assert!(samples.iter().all(|s| s.phase == PenPhase::Hover && s.pressure == 0.0));
    near(samples[0].distance, 128.0 / 255.0, 1e-9);
    assert_eq!((samples[0].x, samples[0].y), (300.0, 900.0));
    // The tool key going up with no contact ends the episode without a sample.
    assert_eq!(samples.last().expect("a sample").x, 0x190 as f64);
}

#[test]
fn a_multitouch_node_has_no_pen_axes_and_reads_nothing() {
    assert!(read(HOVER_ERASER_MT, &PHONE).is_empty());
}

#[test]
fn signed_tilt_gives_android_tilt_and_orientation() {
    // x = -22, y = 40 degrees (ffffffea) is a 45 degree tilt at 30 degrees orientation.
    let s = read(TILT_45_30, &PHONE)[0];
    near(degrees(s.tilt), 45.0, 1.0);
    near(degrees(s.orientation), 30.0, 1.0);
    // x = 30, y = 0 is 30 degrees at -90.
    let s = read(TILT_30_M90, &PHONE)[0];
    near(degrees(s.tilt), 30.0, 1.0);
    near(degrees(s.orientation), -90.0, 1.0);
    // x = 0, y = 45 is 45 degrees at 0.
    let s = read(TILT_BOTH, &PHONE)[0];
    near(degrees(s.tilt), 45.0, 1.0);
    near(degrees(s.orientation), 0.0, 1.0);
}

#[test]
fn an_untilted_pen_reports_zero_tilt() {
    let s = read(TAP_05, &PHONE)[0];
    assert_eq!((s.tilt, s.orientation), (0.0, 0.0));
}

#[test]
fn tilt_is_kept_across_frames_that_do_not_print_it() {
    let samples = read(SWIPE_TILT, &PHONE);
    assert!(samples.len() > 3);
    for s in &samples {
        near(degrees(s.tilt), 45.0, 1.0);
        near(degrees(s.orientation), 30.0, 1.0);
    }
}

#[test]
fn barrel_buttons_are_held_from_the_down_until_released() {
    let primary = read(BARREL_PRIMARY, &PHONE);
    assert_eq!(phases(&primary), [PenPhase::Down, PenPhase::Up]);
    assert_eq!(primary[0].buttons, Buttons { primary: true, secondary: false });
    // BTN_STYLUS goes up in the release frame.
    assert_eq!(primary[1].buttons, Buttons::default());

    let secondary = read(BARREL_SECONDARY, &PHONE);
    assert_eq!(secondary[0].buttons, Buttons { primary: false, secondary: true });

    let both = read(TILT_BOTH, &PHONE);
    assert_eq!(both[0].buttons, Buttons { primary: true, secondary: true });

    let swipe = read(SWIPE_TILT, &PHONE);
    assert!(swipe[..swipe.len() - 1].iter().all(|s| s.buttons.primary && !s.buttons.secondary));
}

#[test]
fn ranges_come_from_the_pen_node_of_the_capabilities_capture() {
    let nodes = parse_input_nodes(TAP_02_LP);
    assert_eq!(nodes.pen.len(), 1);
    let mut reader = PenReader::for_node(&nodes.pen[0], 1080, 2340, 0);
    let samples: Vec<_> = TAP_02.lines().flat_map(|l| reader.feed_line(l)).collect();
    assert_eq!(samples, read(TAP_02, &PHONE));
    near(samples[0].pressure, 0x333 as f64 / 4095.0, 1e-9);
}

#[test]
fn a_half_range_pressure_scales_with_the_node_range() {
    let nodes = parse_input_nodes(VARYING_LP);
    let reader_samples = |text: &str| {
        let mut reader = PenReader::for_node(&nodes.pen[0], 1080, 2340, 0);
        text.lines().flat_map(|l| reader.feed_line(l)).collect::<Vec<_>>()
    };
    let samples = reader_samples(VARYING);
    assert_eq!(samples[0].phase, PenPhase::Down);
    assert!(samples.iter().map(|s| s.pressure).fold(0.0, f64::max) > samples[0].pressure);
}

#[test]
fn the_pen_present_capture_lists_the_pen_node() {
    let nodes = parse_input_nodes(PRESENT);
    assert_eq!(nodes.pen[0].path, "/dev/input/event12");
    assert_eq!(nodes.pen[0].name, "automobile-pen");
}

#[test]
fn hot_plug_lines_are_node_changes() {
    assert_eq!(parse_node_change("add device 13: /dev/input/event12"), Some(NodeChange::Added("/dev/input/event12".into())));
    assert_eq!(parse_node_change("remove device 13: /dev/input/event12"), Some(NodeChange::Removed("/dev/input/event12".into())));
    assert_eq!(parse_node_change("remove device x: /dev/input/event12"), None);
    assert_eq!(parse_node_change("add device 1: /dev/input/mouse0"), None);
    assert_eq!(parse_node_change("  name:     \"automobile-pen\""), None);
    assert_eq!(parse_node_change("[ 1.0] EV_SYN SYN_REPORT 00000000"), None);
}

#[test]
fn the_hot_plug_capture_adds_the_pen_and_removes_it_after_its_stroke() {
    let changes: Vec<_> = HOTPLUG.lines().filter_map(parse_node_change).collect();
    assert_eq!(changes.len(), 14);
    assert_eq!(changes[12], NodeChange::Added("/dev/input/event12".into()));
    assert_eq!(changes[13], NodeChange::Removed("/dev/input/event12".into()));
    let samples = read(HOTPLUG, &PHONE);
    assert_eq!(samples.first().expect("a sample").phase, PenPhase::Down);
    assert_eq!(samples.last().expect("a sample").phase, PenPhase::Up);
    assert_eq!(samples.iter().filter(|s| s.phase == PenPhase::Up).count(), 1);
}

fn event(t: &str, path: &str, rest: &str) -> String {
    format!("[ {t}] {path}{rest}")
}

#[test]
fn removing_the_node_mid_contact_ends_it_and_forgets_the_pen() {
    let mut reader = PenReader::new(PHONE, PenAxes::default());
    let lines = [
        event("1.000000", "/dev/input/event12: ", "EV_KEY BTN_DIGI DOWN"),
        event("1.000000", "/dev/input/event12: ", "EV_KEY BTN_TOUCH DOWN"),
        event("1.000000", "/dev/input/event12: ", "EV_ABS ABS_X 0000010e"),
        event("1.000000", "/dev/input/event12: ", "EV_ABS ABS_Y 00000064"),
        event("1.000000", "/dev/input/event12: ", "EV_ABS ABS_TILT_X ffffffea"),
        event("1.000000", "/dev/input/event12: ", "EV_SYN SYN_REPORT 00000000"),
    ];
    let down: Vec<_> = lines.iter().flat_map(|l| reader.feed_line(l)).collect();
    assert_eq!(phases(&down), [PenPhase::Down]);
    assert!(down[0].tilt > 0.3);
    // Another node going away changes nothing.
    assert!(reader.feed_line("remove device 3: /dev/input/event2").is_empty());
    let up = reader.feed_line("remove device 13: /dev/input/event12");
    assert_eq!(phases(&up), [PenPhase::Up]);
    assert_eq!((up[0].x, up[0].y), (270.0, 100.0));
    // The replugged pen starts over: no tilt, no position, nothing until it reports one.
    let again = [
        event("9.000000", "/dev/input/event12: ", "EV_KEY BTN_DIGI DOWN"),
        event("9.000000", "/dev/input/event12: ", "EV_SYN SYN_REPORT 00000000"),
        event("9.100000", "/dev/input/event12: ", "EV_ABS ABS_X 00000001"),
        event("9.100000", "/dev/input/event12: ", "EV_ABS ABS_Y 00000002"),
        event("9.100000", "/dev/input/event12: ", "EV_SYN SYN_REPORT 00000000"),
    ];
    let hover: Vec<_> = again.iter().flat_map(|l| reader.feed_line(l)).collect();
    assert_eq!(phases(&hover), [PenPhase::Hover]);
    assert_eq!(hover[0].tilt, 0.0);
}

#[test]
fn a_pen_leaving_range_mid_contact_ends_the_contact() {
    let mut reader = PenReader::new(PHONE, PenAxes::default());
    let lines = [
        "[ 1.000000] EV_KEY BTN_TOOL_PEN DOWN",
        "[ 1.000000] EV_KEY BTN_TOUCH DOWN",
        "[ 1.000000] EV_ABS ABS_X 00000010",
        "[ 1.000000] EV_ABS ABS_Y 00000020",
        "[ 1.000000] EV_SYN SYN_REPORT 00000000",
        "[ 1.050000] EV_KEY BTN_TOOL_PEN UP",
        "[ 1.050000] EV_SYN SYN_REPORT 00000000",
        "[ 1.060000] EV_SYN SYN_REPORT 00000000",
    ];
    let samples: Vec<_> = lines.iter().flat_map(|l| reader.feed_line(l)).collect();
    assert_eq!(phases(&samples), [PenPhase::Down, PenPhase::Up]);
    assert_eq!(samples[1].t_ms, 1050);
}

#[test]
fn a_contact_with_no_tool_key_is_still_a_stylus() {
    // getevent doesn't replay a tool key held before it started.
    let text = "[ 1.0] EV_KEY BTN_TOUCH DOWN\n[ 1.0] EV_ABS ABS_X 00000001\n[ 1.0] EV_ABS ABS_Y 00000001\n[ 1.0] EV_SYN SYN_REPORT 00000000\n[ 1.1] EV_KEY BTN_TOUCH UP\n[ 1.1] EV_SYN SYN_REPORT 00000000\n";
    assert_eq!(phases(&read(text, &PHONE)), [PenPhase::Down, PenPhase::Up]);
}

#[test]
fn a_node_filter_keeps_one_nodes_lines() {
    let nodes = parse_input_nodes(TAP_02_LP);
    let mut reader = PenReader::for_node(&nodes.pen[0], 1080, 2340, 0);
    let other = "[ 86.0] /dev/input/event3: EV_KEY BTN_TOUCH DOWN";
    assert!(reader.feed_line(other).is_empty());
    let samples: Vec<_> = TAP_02.lines().flat_map(|l| reader.feed_line(l)).collect();
    assert_eq!(samples.len(), 2);
    // Node-specific output has no path token and is read as the node's.
    let bare: Vec<_> = TAP_02.lines().map(|l| l.replace("/dev/input/event12: ", "")).collect();
    let mut reader = PenReader::for_node(&nodes.pen[0], 1080, 2340, 0);
    assert_eq!(bare.iter().flat_map(|l| reader.feed_line(l)).count(), 2);
}

#[test]
fn headers_blanks_and_garbage_are_ignored() {
    let mut reader = PenReader::new(PHONE, PenAxes::default());
    for line in [
        "",
        "add device 1: /dev/input/event0",
        "  name: \"x\"",
        "[ nope] EV_SYN SYN_REPORT 00000000",
        "[ 1.0] EV_SYN SYN_REPORT 00000001",
        "[ 1.0] EV_ABS ABS_X zz",
    ] {
        assert!(reader.feed_line(line).is_empty(), "{line}");
    }
}

fn sample(t_ms: u64, pressure: f64) -> PenSample {
    PenSample {
        t_ms,
        x: t_ms as f64,
        y: 0.0,
        pressure,
        distance: 0.0,
        tilt: 0.0,
        orientation: 0.0,
        buttons: Buttons::default(),
        eraser: false,
        phase: PenPhase::Move,
    }
}

#[test]
fn a_path_stays_bounded_and_keeps_a_brief_pressure_peak() {
    let mut path = PenPath::default();
    for t in 0..300 {
        path.push(sample(t, if t == 2 { 0.9 } else { 0.2 }));
    }
    assert!(path.samples().len() <= MAX_SAMPLES);
    assert!(path.samples().iter().any(|s| s.pressure == 0.9));
    assert_eq!(path.samples()[0].t_ms, 0);
    assert_eq!(path.samples().last().expect("a sample").t_ms, 299);
    assert!(path.samples().windows(2).all(|w| w[0].t_ms < w[1].t_ms));
}

#[test]
fn a_path_below_the_cap_keeps_every_sample() {
    let mut path = PenPath::default();
    for t in 0..MAX_SAMPLES as u64 {
        path.push(sample(t, 0.5));
    }
    assert_eq!(path.samples().len(), MAX_SAMPLES);
}

/// The raw frames a capture's contact has, for comparing with what `read` keeps.
fn raw_contact(text: &str) -> Vec<PenSample> {
    let mut reader = PenReader::new(PHONE, PenAxes::default());
    text.lines().flat_map(|l| reader.feed_line(l)).collect()
}

fn assert_long_stroke(text: &str, seconds: f64) {
    let raw = raw_contact(text);
    let kept = read(text, &PHONE);
    assert!(raw.len() > MAX_SAMPLES, "{} raw samples", raw.len());
    assert!(kept.len() <= MAX_SAMPLES, "{} kept", kept.len());
    assert_eq!(kept[0], raw[0]);
    assert_eq!(kept.last(), raw.last());
    let span = (kept.last().expect("a sample").t_ms - kept[0].t_ms) as f64 / 1000.0;
    near(span, seconds, 0.05);
    // `seconds` is the contact's kernel span to the release.
    let max = |v: &[PenSample]| v.iter().map(|s| s.pressure).fold(f64::MIN, f64::max);
    let min = |v: &[PenSample]| v.iter().map(|s| s.pressure).fold(f64::MAX, f64::min);
    assert_eq!(max(&kept), max(&raw));
    assert_eq!(min(&kept), min(&raw));
}

#[test]
fn the_5_second_stroke_keeps_its_kernel_span() {
    let kept = read(STROKE_5S, &PHONE);
    // 206.402369 to 211.404056 on the kernel clock, then the release at 211.404516.
    assert_eq!(kept[0].t_ms, 206402);
    let up = kept.last().expect("a sample");
    assert_eq!((up.phase, up.t_ms), (PenPhase::Up, 211405));
    assert_eq!(kept[kept.len() - 2].t_ms, 211404);
    assert_long_stroke(STROKE_5S, 5.003);
}

#[test]
fn the_long_strokes_stay_bounded_with_their_endpoints_and_pressure_extremes() {
    assert_long_stroke(STROKE_21S, 21.0);
    assert_long_stroke(STROKE_22S, 22.0);
    assert_long_stroke(STROKE_22_5S, 22.5);
}

#[test]
fn a_hover_episode_is_bounded_separately_from_the_contact_after_it() {
    let mut text = String::from("[ 1.0] EV_KEY BTN_DIGI DOWN\n[ 1.0] EV_ABS ABS_Y 00000001\n");
    for i in 0..250 {
        text.push_str(&format!(
            "[ {}.{:03}] EV_ABS ABS_X {:08x}\n[ {}.{:03}] EV_ABS ABS_DISTANCE {:08x}\n",
            2 + i / 1000,
            i % 1000,
            i,
            2 + i / 1000,
            i % 1000,
            10 + i % 200
        ));
        text.push_str(&format!("[ {}.{:03}] EV_SYN SYN_REPORT 00000000\n", 2 + i / 1000, i % 1000));
    }
    text.push_str(
        "[ 3.0] EV_KEY BTN_TOUCH DOWN\n[ 3.0] EV_SYN SYN_REPORT 00000000\n[ 3.1] EV_KEY BTN_TOUCH UP\n[ 3.1] EV_SYN SYN_REPORT 00000000\n",
    );
    let kept = read(&text, &PHONE);
    let hovers = kept.iter().filter(|s| s.phase == PenPhase::Hover).count();
    assert!((50..=MAX_SAMPLES).contains(&hovers), "{hovers}");
    assert_eq!(phases(&kept[hovers..]), [PenPhase::Down, PenPhase::Up]);
}
