use super::*;

const BENCH: &str =
    "| Benchmark | simee |\n| --- | --- |\n| [Android boot, API 36](#x) | 9.5 s cold, 3.5 s warm, 2.09 GB |\n\nprose with 77 in it\n";

const SYNTH: &str = r#"
feature: scene/spin
title: A phone turns
caption: Boots in 9.5 s on API 36.
duration_s: 8
steps:
  - {at_s: 0.5, target: scene, action: spin, with: {degrees: 90}}
  - {at_s: 6.2, target: window, action: select_pane, with: {pane: Network}}
camera:
  rig: orbit
  moments:
    - {at_s: 6.2, name: money shot, target: Network pane}
cut_points: {in_s: 0.2, out_s: 7.8}
"#;

const IOS: &str = r#"
feature: net/shaping
title: Shaping
caption: A slow link.
duration_s: 10
setup:
  devices:
    - {id: phone, platform: ios, os: "18.2", profile: iphone-16, fixture: "net:fixtures/shaper"}
steps:
  - {at_s: 1, target: device, action: tap, device: phone, with: {x: 10, y: 20}}
needs: [macos, ios-simulator]
"#;

fn parse(y: &str) -> Result<Clip, DemoError> {
    Clip::parse(y)
}

fn msg(y: &str) -> String {
    parse(y).expect_err("rejected").message
}

#[test]
fn synthetic_clip_parses_with_no_device() {
    let c = parse(SYNTH).expect("clip");
    assert!(c.synthetic());
    assert_eq!(c.steps.len(), 2);
    assert_eq!(c.camera.moments[0].name, "money shot");
    c.check("demos/scene/spin.yaml", BENCH).expect("place and caption");
}

#[test]
fn device_clip_parses_and_checks_needs() {
    let c = parse(IOS).expect("clip");
    assert!(!c.synthetic());
    assert_eq!(c.needs, [Need::Macos, Need::IosSimulator]);
    c.check("/repo/demos/net/shaping.yaml", BENCH).expect("no numbers in the caption");
}

#[test]
fn duration_is_five_to_fifteen_seconds() {
    for ok in ["8", "15", "9.5"] {
        parse(&SYNTH.replace("duration_s: 8", &format!("duration_s: {ok}"))).expect(ok);
    }
    parse(&IOS.replace("duration_s: 10", "duration_s: 5")).expect("5 s is the shortest");
    for bad in ["4.9", "15.1", "0", "-3"] {
        assert!(msg(&SYNTH.replace("duration_s: 8", &format!("duration_s: {bad}"))).contains("duration_s"), "{bad}");
    }
}

#[test]
fn caption_numbers_must_name_a_benchmark_row() {
    let c = parse(SYNTH).expect("clip");
    let e = c.check("demos/scene/spin.yaml", "| a | 9.5 |\n").expect_err("36 is no row's number");
    assert!(e.message.contains("`36`"), "{e}");
    // A number in prose, outside a table row, names nothing.
    let mut c = c;
    c.caption = "Done in 77 s".to_owned();
    assert!(c.check("demos/scene/spin.yaml", BENCH).is_err());
    c.caption = "No figures here, only h264 and x86_64.".to_owned();
    c.check("demos/scene/spin.yaml", BENCH).expect("names with digits are not figures");
}

#[test]
fn numbers_are_read_as_written() {
    assert_eq!(numbers("9.5 s, 2.09 GB, 1,000 and 610."), ["9.5", "2.09", "1000", "610"]);
    assert_eq!(numbers("API36 h264 3x"), ["3"]);
    assert!(benchmark_numbers(BENCH).contains("2.09"));
    assert!(!benchmark_numbers(BENCH).contains("77"));
}

#[test]
fn feature_matches_the_file() {
    let c = parse(SYNTH).expect("clip");
    assert!(c.check("demos/other/spin.yaml", BENCH).is_err());
    assert!(c.check("spin.yaml", BENCH).is_err());
    assert_eq!(place("demos/net/shaping.yaml"), Some(("net".to_owned(), "shaping".to_owned())));
    assert_eq!(place("demos/Net/shaping.yaml"), None);
}

#[test]
fn fixtures_come_from_the_area_never_a_users_device() {
    assert!(msg(&IOS.replace("net:fixtures/shaper", "Pixel_8_API_36")).contains("fixture"));
    assert!(msg(&IOS.replace("net:fixtures/shaper", "scene:fixtures")).contains("fixture"));
    assert!(msg(&IOS.replace(", fixture: \"net:fixtures/shaper\"", "")).contains("names its fixture"));
    parse(&IOS.replace("net:fixtures/shaper", "net:fixtures")).expect("bare area fixtures");
}

#[test]
fn needs_follow_the_devices() {
    assert!(msg(&IOS.replace("needs: [macos, ios-simulator]", "needs: [ios-simulator]")).contains("needs is"));
    assert!(msg(&IOS.replace("needs: [macos, ios-simulator]", "needs: [macos, ios-simulator, android-emulator]")).contains("needs is"));
    assert!(msg(&SYNTH.replace("cut_points", "needs: [android-emulator]\ncut_points")).contains("lists none"));
    assert!(msg(&IOS.replace("needs: [macos, ios-simulator]", "needs: [synthetic, macos]")).contains("alone"));
    parse(&SYNTH.replace("cut_points", "needs: [synthetic]\ncut_points")).expect("explicit synthetic");
    let android = IOS.replace("platform: ios", "platform: android").replace("[macos, ios-simulator]", "[android-emulator]");
    parse(&android).expect("android clip");
    assert!(msg(&IOS.replace("needs: [macos, ios-simulator]", "needs: [vr]")).contains("vr"));
}

#[test]
fn steps_and_times_are_checked() {
    assert!(msg(&SYNTH.replace("at_s: 6.2, target: window", "at_s: 8.5, target: window")).contains("outside"));
    assert!(msg(&SYNTH.replace("at_s: 0.5", "at_s: 7")).contains("in order"));
    assert!(msg(&SYNTH.replace("at_s: 6.2, name", "at_s: 9, name")).contains("moment"));
    assert!(msg(&SYNTH.replace("in_s: 0.2, out_s: 7.8", "in_s: 5, out_s: 4")).contains("cut_points"));
    assert!(msg(&IOS.replace("device: phone,", "device: tablet,")).contains("tablet"));
    assert!(msg(&SYNTH.replace("target: scene", "target: scene, device: x")).contains("not a device step"));
}

#[test]
fn yaml_errors_carry_a_position_and_unknown_keys_are_refused() {
    let e = parse(&SYNTH.replace("title:", "subtitle:")).expect_err("unknown key");
    assert!(e.line > 0, "{e}");
    assert!(parse(&format!("{SYNTH}\nbogus: 1\n")).is_err());
}

#[test]
fn catalog_is_sorted_and_reports_each_file() {
    let files = vec![
        ("demos/scene/spin.yaml".to_owned(), SYNTH.to_owned()),
        ("demos/net/shaping.yaml".to_owned(), IOS.to_owned()),
        ("demos/net/bad.yaml".to_owned(), "feature: x".to_owned()),
    ];
    let c = catalog(&files, BENCH);
    assert_eq!(
        c.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        ["demos/net/bad.yaml", "demos/net/shaping.yaml", "demos/scene/spin.yaml"]
    );
    assert!(c[0].clip.is_err() && c[1].clip.is_ok() && c[2].clip.is_ok());
}
