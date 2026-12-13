use super::*;
use crate::ios_ax::{Observation, Reply, Screen, WindowKind};
use crate::{ax, uiautomator};

const FORM_API36: &str = include_str!("../testdata/a11y-uiautomator-api36-form.xml");
const SETTINGS_API34: &str = include_str!("../testdata/a11y-uiautomator-api34-settings.xml");
const FORM_IOS: &str = include_str!("../testdata/a11y-ax-form-ios27.2.json");
const KEYBOARD: &str = include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json");
const ACCESSIBILITY: &str = include_str!("../testdata/a11y-axserver-accessibility-ios27.2.json");
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");

/// The Pixel 8 form capture's density (420 dpi, 2.625 px per dp) and the iPhone 17's scale.
const API36_SCALE: Option<f64> = Some(420.0 / 160.0);
const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

fn android_form() -> A11yNode {
    uiautomator::parse(FORM_API36).expect("form dump")
}

fn ios_form() -> A11yNode {
    ax::convert(&serde_json::from_str(FORM_IOS).expect("ax json"), 3.0)
}

fn observe(json: &str) -> Observation {
    match crate::ios_ax::parse(json.as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

fn app_window(json: &str) -> A11yNode {
    let o = observe(json);
    o.windows.into_iter().find(|w| w.kind == WindowKind::Application).expect("an app window").root
}

fn of(r: &Report, rule: Rule) -> Vec<(&str, &str)> {
    r.findings.iter().filter(|f| f.rule == rule).map(|f| (f.node.as_str(), f.message.as_str())).collect()
}

fn counts(r: &Report) -> [usize; 3] {
    [Rule::MissingContentDescription, Rule::TouchTargetTooSmall, Rule::UnlabeledFormInput].map(|rule| r.summary[&rule])
}

fn button(id: &str, x: i32, y: i32, w: i32, h: i32) -> A11yNode {
    let mut n = A11yNode::new(Role::Button);
    n.id = id.into();
    n.label = Some(id.into());
    n.actions = vec!["click".into()];
    n.bounds = Some(Bounds { x, y, width: w, height: h });
    n
}

#[test]
fn the_android_form_has_an_unnamed_icon_button_an_unlabeled_field_and_a_small_button() {
    let r = audit(&android_form(), API36_SCALE);
    assert_eq!(
        of(&r, Rule::MissingContentDescription),
        [
            ("0.0.0.2", "Interactive element (android.widget.ImageButton) lacks an accessible label"),
            ("0.0.0.5", "Interactive element (android.widget.EditText) lacks an accessible label"),
        ]
    );
    // The field's hint isn't a label, and no TextView sits within 50 dp of it.
    assert_eq!(of(&r, Rule::UnlabeledFormInput), [("0.0.0.5", "Form input (android.widget.EditText) lacks an accessible label")]);
    // 90 x 90 px at 2.625 px per dp is 34 dp.
    assert_eq!(of(&r, Rule::TouchTargetTooSmall), [("0.0.0.3", "Touch target is too small: 34x34 (minimum: 44x44)")]);
    assert_eq!(r.findings.iter().find(|f| f.rule == Rule::TouchTargetTooSmall).and_then(|f| f.size), Some((34, 34)));
    assert_eq!(counts(&r), [2, 1, 1]);
    assert!(r.not_evaluated.is_empty() && r.truncated.is_none());
    // Errors come before warnings.
    assert_eq!(r.findings.last().map(|f| f.severity), Some(Severity::Warning));
}

#[test]
fn the_ios_form_has_the_same_three_problems_in_points() {
    let r = audit(&ios_form(), Some(3.0));
    assert_eq!(
        of(&r, Rule::MissingContentDescription),
        [
            ("0.2", "Interactive element (button) lacks an accessible label"),
            ("0.4", "Interactive element (text_field) lacks an accessible label")
        ]
    );
    assert_eq!(of(&r, Rule::UnlabeledFormInput), [("0.4", "Form input (text_field) lacks an accessible label")]);
    // The 30 pt button, and the 36 pt and 40 pt tall rows.
    assert_eq!(
        of(&r, Rule::TouchTargetTooSmall),
        [
            ("0.3", "Touch target is too small: 30x30 (minimum: 44x44)"),
            ("0.4", "Touch target is too small: 300x36 (minimum: 44x44)"),
            ("0.5", "Touch target is too small: 300x40 (minimum: 44x44)"),
        ]
    );
}

#[test]
fn the_android_settings_screen_has_one_unnamed_control() {
    let tree = uiautomator::parse(SETTINGS_API34).expect("settings dump");
    for dpi in [420, 440] {
        let r = audit(&tree, android_scale(dpi));
        assert_eq!(counts(&r), [1, 0, 0], "{dpi} dpi");
    }
}

#[test]
fn the_recorded_ios_screens_pin_their_findings() {
    // The keyboard capture: two unnamed controls and nine small ones in the app, and keys under 44 pt.
    let r = audit(&app_window(KEYBOARD), Some(3.0));
    assert_eq!(counts(&r), [2, 9, 0]);
    let keyboard = observe(KEYBOARD).windows.into_iter().find(|w| w.kind == WindowKind::Keyboard).expect("keyboard");
    assert_eq!(counts(&audit(&keyboard.root, Some(3.0))), [3, 33, 0]);
    assert_eq!(counts(&audit(&app_window(ACCESSIBILITY), Some(3.0))), [0, 33, 0]);
    let alert = observe(ALERT).windows.into_iter().find(|w| w.kind == WindowKind::Alert).expect("alert");
    assert_eq!(counts(&audit(&alert.root, Some(3.0))), [0, 8, 0]);
}

#[test]
fn an_unknown_scale_is_reported_not_guessed() {
    for scale in [None, Some(0.0), Some(f64::NAN)] {
        let r = audit(&android_form(), scale);
        // The size rule is skipped, and so is the nearby-label half of the input rule.
        assert_eq!(counts(&r), [2, 0, 0]);
        let rules: Vec<Rule> = r.not_evaluated.iter().map(|n| n.rule).collect();
        assert_eq!(rules, [Rule::TouchTargetTooSmall, Rule::UnlabeledFormInput]);
        assert!(r.not_evaluated[1].reason.contains("1 input"), "{}", r.not_evaluated[1].reason);
    }
    // A screen with nothing to measure has nothing to report.
    assert!(audit(&A11yNode::new(Role::Application), None).not_evaluated.is_empty());
    assert_eq!(android_scale(0), None);
    assert_eq!(android_scale(320), Some(2.0));
}

#[test]
fn a_nearby_label_names_an_input_and_a_far_one_does_not() {
    let field = |y| {
        let mut f = A11yNode::new(Role::TextField);
        f.bounds = Some(Bounds { x: 0, y, width: 300, height: 100 });
        f
    };
    let label = |y| {
        let mut l = A11yNode::new(Role::Text);
        l.label = Some("Name".into());
        l.bounds = Some(Bounds { x: 0, y, width: 100, height: 20 });
        l
    };
    let screen = |label_y| {
        let mut root = A11yNode::new(Role::Application);
        root.children = vec![label(label_y), field(100)];
        crate::finish(&mut root, false);
        root
    };
    // 2x: the gate is 100 px. A label ending at y=60 leaves a 40 px gap, one ending at 0 leaves 100.
    assert_eq!(counts(&audit(&screen(40), Some(2.0))), [0, 0, 0]);
    assert_eq!(counts(&audit(&screen(-20), Some(2.0))), [0, 0, 0], "exactly at the gate");
    assert_eq!(counts(&audit(&screen(-21), Some(2.0))), [0, 0, 1]);
    // The gate follows the scale: the same layout at 1x is farther than 50 pt.
    assert_eq!(counts(&audit(&screen(-20), Some(1.0))), [0, 0, 1]);
}

#[test]
fn a_container_named_by_its_descendants_is_not_missing_a_description() {
    let mut row = button("row", 0, 0, 400, 100);
    row.label = None;
    let mut title = A11yNode::new(Role::Text);
    title.label = Some("Wi-Fi".into());
    let mut glyph = A11yNode::new(Role::Text);
    glyph.label = Some("•".into());
    let mut named = row.clone();
    named.children = vec![title];
    let mut decorated = row;
    decorated.children = vec![glyph];
    let mut root = A11yNode::new(Role::Application);
    root.children = vec![named, decorated];
    crate::finish(&mut root, false);
    let r = audit(&root, Some(1.0));
    assert_eq!(of(&r, Rule::MissingContentDescription).iter().map(|f| f.0).collect::<Vec<_>>(), ["0.1"]);
}

#[test]
fn the_cap_keeps_errors_first_and_counts_what_it_left_out() {
    let mut root = A11yNode::new(Role::Application);
    // 55 small, named buttons (warnings), then 10 unnamed ones that are small too (an error each).
    root.children = (0..55).map(|i| button("b", 0, i * 10, 10, 10)).collect();
    root.children.extend((0..10).map(|i| {
        let mut b = button("u", 0, 1000 + i * 10, 10, 10);
        b.label = None;
        b
    }));
    crate::finish(&mut root, false);
    let r = audit(&root, Some(1.0));
    assert_eq!(r.findings.len(), MAX_FINDINGS);
    assert_eq!(r.summary[&Rule::MissingContentDescription], 10);
    assert_eq!(r.summary[&Rule::TouchTargetTooSmall], 65);
    assert!(r.findings[..10].iter().all(|f| f.severity == Severity::Error));
    let t = r.truncated.expect("truncated");
    assert_eq!((t.total, t.omitted), (75, 25));
    assert_eq!(t.omitted_by_rule, BTreeMap::from([(Rule::TouchTargetTooSmall, 25)]));
    // At the cap nothing is reported as cut.
    assert!(cap(r.findings, Vec::new()).truncated.is_none());
}

#[test]
fn fingerprints_are_stable_across_reads_and_pinned() {
    let a = audit(&android_form(), API36_SCALE);
    let b = audit(&android_form(), API36_SCALE);
    assert_eq!(a, b);
    let small = a.findings.iter().find(|f| f.rule == Rule::TouchTargetTooSmall).expect("small button");
    assert_eq!(small.fingerprint, "198869d5fccafcae71f5f969da976e6b");
    // The same element under two rules, and two elements under one, differ.
    let prints: std::collections::BTreeSet<&str> = a.findings.iter().map(|f| f.fingerprint.as_str()).collect();
    assert_eq!(prints.len(), a.findings.len());
    // A moved element is a new finding.
    let mut moved = android_form();
    moved.children[0].children[0].children[3].bounds.as_mut().expect("box").y += 1;
    let c = audit(&moved, API36_SCALE);
    let moved_print = &c.findings.iter().find(|f| f.rule == Rule::TouchTargetTooSmall).expect("small").fingerprint;
    assert_ne!(moved_print, &small.fingerprint);
}
