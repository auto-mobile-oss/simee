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
    root.children = (0..55).map(|i| button(&format!("b{i}"), 0, i * 10, 10, 10)).collect();
    root.children.extend((0..10).map(|i| {
        let mut b = button(&format!("u{i}"), 0, 1000 + i * 10, 10, 10);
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

fn new_rules(r: &Report) -> [usize; 3] {
    [Rule::DuplicateLabel, Rule::MissingHeading, Rule::FocusOrder].map(|rule| r.summary[&rule])
}

fn text(id: &str, y: i32) -> A11yNode {
    let mut n = A11yNode::new(Role::Text);
    n.id = id.into();
    n.label = Some(id.into());
    n.bounds = Some(Bounds { x: 0, y, width: 400, height: 40 });
    n
}

fn group(id: &str, children: Vec<A11yNode>) -> A11yNode {
    let mut n = A11yNode::new(Role::Group);
    n.id = id.into();
    n.children = children;
    n
}

/// A screen of `n` sections, each a group of two texts, whose headings are `known` (`Some(false)`
/// on every node, as a reader that reports them gives) or not reported (`None`).
fn sectioned(n: usize, known: Option<bool>) -> A11yNode {
    let mut root = group(
        "0",
        (0..n)
            .map(|i| group(&format!("0.{i}"), vec![text(&format!("a{i}"), i as i32 * 100), text(&format!("b{i}"), i as i32 * 100 + 50)]))
            .collect(),
    );
    if known.is_some() {
        let mut stack = vec![&mut root];
        while let Some(node) = stack.pop() {
            node.heading = known;
            stack.extend(node.children.iter_mut());
        }
    }
    root
}

#[test]
fn recorded_forms_and_settings_have_none_of_the_new_findings() {
    let settings = uiautomator::parse(SETTINGS_API34).expect("settings dump");
    for (tree, scale) in [(android_form(), API36_SCALE), (ios_form(), Some(3.0)), (settings, Some(2.625))] {
        assert_eq!(new_rules(&audit(&tree, scale)), [0, 0, 0]);
    }
}

#[test]
fn the_ios_accessibility_settings_screen_has_no_chevron_or_scroll_bar_duplicates() {
    let r = audit(&app_window(ACCESSIBILITY), Some(3.0));
    let dups = of(&r, Rule::DuplicateLabel);
    assert!(!dups.iter().any(|(_, m)| m.ends_with("\"chevron\"")), "an accessory inside a row is not a stop: {dups:?}");
    assert_eq!(r.summary[&Rule::DuplicateLabel], 0, "{dups:?}");
    assert_eq!(r.summary[&Rule::FocusOrder], 0, "a cell listed twice is one stop: {:?}", of(&r, Rule::FocusOrder));
    assert!(!dups.iter().any(|(_, m)| m.contains("scroll bar")), "a scroll bar is not a control: {dups:?}");
    assert!(
        r.findings.iter().filter(|f| f.rule == Rule::DuplicateLabel).all(|f| f.severity == Severity::Warning && f.criterion == "2.4.6")
    );
}

#[test]
fn the_ios_keyboard_screen_reads_suggestions_after_what_is_below_it() {
    let r = audit(&app_window(KEYBOARD), Some(3.0));
    let jumps: Vec<&str> = r.findings.iter().filter(|f| f.rule == Rule::FocusOrder).map(|f| f.message.as_str()).collect();
    assert_eq!(jumps.len(), 1, "{jumps:?}");
    assert!(r.findings.iter().any(|f| f.rule == Rule::FocusOrder && f.severity == Severity::Warning && f.criterion == "2.4.3"));
}

#[test]
fn a_repeated_label_on_separate_controls_is_flagged_once_per_repeat() {
    let tree = group("0", vec![button("Delete", 0, 0, 200, 100), button("Keep", 0, 100, 200, 100), button("delete ", 0, 200, 200, 100)]);
    let r = audit(&tree, Some(1.0));
    assert_eq!(of(&r, Rule::DuplicateLabel), [("delete ", "Another control (Delete) has the same label \"delete\"")]);
}

#[test]
fn a_clickable_row_and_the_clickable_text_inside_it_are_one_action() {
    let mut row = button("Save", 0, 0, 200, 100);
    row.id = "0.0".into();
    let mut inner = button("Save", 0, 0, 100, 100);
    inner.id = "0.0.0".into();
    row.children.push(inner);
    let mut other = button("Save", 0, 200, 200, 100);
    other.id = "0.10".into();
    let tree = group("0", vec![row, other]);
    let r = audit(&tree, Some(1.0));
    assert_eq!(of(&r, Rule::DuplicateLabel).iter().map(|(n, _)| *n).collect::<Vec<_>>(), ["0.10"], "0.10 is not inside 0.0");
}

#[test]
fn a_screen_with_three_sections_and_no_heading_gets_an_info() {
    let r = audit(&sectioned(3, Some(false)), Some(1.0));
    assert_eq!(of(&r, Rule::MissingHeading), [("0", "The screen has 3 sections and no heading")]);
    assert_eq!(r.findings[0].severity, Severity::Info);
    assert_eq!(r.findings[0].criterion, "1.3.1, 2.4.6");
    assert_eq!(new_rules(&audit(&sectioned(2, Some(false)), Some(1.0))), [0, 0, 0], "two sections don't need one");
}

#[test]
fn one_heading_anywhere_satisfies_the_rule() {
    let mut tree = sectioned(4, Some(false));
    tree.children[1].children[0].heading = Some(true);
    assert_eq!(audit(&tree, Some(1.0)).summary[&Rule::MissingHeading], 0);
    let mut by_role = sectioned(4, Some(false));
    by_role.children[2].children[1].role = Role::Heading;
    assert_eq!(audit(&by_role, Some(1.0)).summary[&Rule::MissingHeading], 0);
}

#[test]
fn a_platform_that_reports_no_headings_is_not_evaluated_for_them() {
    let r = audit(&sectioned(3, None), Some(1.0));
    assert_eq!(r.summary[&Rule::MissingHeading], 0);
    assert_eq!(
        r.not_evaluated,
        [NotEvaluated { rule: Rule::MissingHeading, reason: "the platform doesn't report which elements are headings".into() }]
    );
}

#[test]
fn reading_order_that_jumps_back_up_is_a_warning_and_going_down_or_sideways_is_not() {
    let mut a = text("a", 100);
    a.bounds = Some(Bounds { x: 0, y: 100, width: 100, height: 40 });
    let mut b = text("b", 100);
    b.bounds = Some(Bounds { x: 200, y: 105, width: 100, height: 40 });
    let c = text("c", 300);
    let d = text("d", 0);
    let ok = group("0", vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(audit(&ok, Some(1.0)).summary[&Rule::FocusOrder], 0);
    let r = audit(&group("0", vec![a, b, c, d]), Some(1.0));
    assert_eq!(of(&r, Rule::FocusOrder), [("d", "Reading order jumps up the screen from c to this element")]);
    assert_eq!(r.findings[0].severity, Severity::Warning);
}

#[test]
fn the_new_rules_need_no_scale_and_a_baseline_compares_them_by_fingerprint() {
    let mut second = button("Delete", 0, 200, 200, 100);
    second.id = "1".into();
    let tree = group("0", vec![button("Delete", 0, 0, 200, 100), second]);
    let (found, not_evaluated) = evaluate(&tree, None);
    assert!(found.iter().any(|f| f.rule == Rule::DuplicateLabel) && not_evaluated.iter().all(|n| n.rule == Rule::TouchTargetTooSmall));
    let again = evaluate(&tree, None).0;
    let (a, b): (Vec<_>, Vec<_>) = (found.iter().map(|f| &f.fingerprint).collect(), again.iter().map(|f| &f.fingerprint).collect());
    assert_eq!(a, b, "stable across runs");
}

#[test]
fn an_info_finding_fails_neither_error_nor_warning_levels() {
    use crate::audit_baseline::FailOn;
    let r = audit(&sectioned(3, Some(false)), Some(1.0));
    assert!(FailOn::Warning.passes(&r.findings) && FailOn::Error.passes(&r.findings));
}

/// A list row: one clickable element holding a title, a subtitle and a top-aligned trailing time.
fn list_row(id: &str, y: i32) -> A11yNode {
    let mut row = button(id, 0, y, 400, 80);
    row.label = None;
    row.children = vec![text(&format!("{id}.title"), y + 8), text(&format!("{id}.sub"), y + 36), text(&format!("{id}.time"), y + 8)];
    for (i, c) in row.children.iter_mut().enumerate() {
        c.id = format!("{id}.{i}");
        c.bounds = Some(Bounds { x: if i == 2 { 300 } else { 0 }, y: c.bounds.map_or(0, |b| b.y), width: 100, height: 20 });
    }
    row
}

#[test]
fn a_list_row_is_one_reading_stop_so_its_trailing_timestamp_is_not_a_jump() {
    let mut a = list_row("0.0", 0);
    let mut b = list_row("0.1", 100);
    a.id = "0.0".into();
    b.id = "0.1".into();
    let tree = group("0", vec![a, b]);
    let r = audit(&tree, Some(1.0));
    assert_eq!(r.summary[&Rule::FocusOrder], 0, "{:?}", r.findings);
    assert_eq!(r.summary[&Rule::DuplicateLabel], 0);
}

#[test]
fn heading_is_not_evaluated_the_same_way_with_or_without_a_scale() {
    let tree = sectioned(3, None);
    for scale in [Some(1.0), None] {
        let r = audit(&tree, scale);
        assert!(r.not_evaluated.iter().any(|n| n.rule == Rule::MissingHeading));
        assert_eq!(r.summary[&Rule::MissingHeading], 0);
    }
}

#[test]
fn a_clickable_screen_root_does_not_hide_the_buttons_inside_it() {
    let mut a = button("Delete", 0, 0, 200, 100);
    a.id = "0.0".into();
    let mut b = button("Delete", 0, 100, 200, 100);
    b.id = "0.1".into();
    let mut up = button("Back", 0, 0, 200, 100);
    up.id = "0.2".into();
    let mut root = group("0", vec![a, b, up]);
    root.actions = vec!["click".into()];
    root.bounds = Some(Bounds { x: 0, y: 0, width: 400, height: 2000 });
    let r = audit(&root, Some(1.0));
    assert_eq!(r.summary[&Rule::DuplicateLabel], 1, "{:?}", r.findings);
    assert_eq!(r.summary[&Rule::FocusOrder], 1, "{:?}", r.findings);
}

#[test]
fn two_clickable_cards_each_holding_a_clickable_share_button_are_duplicates() {
    let card = |id: &str, y: i32| {
        let mut c = button(&format!("card{id}"), 0, y, 400, 200);
        c.id = id.into();
        let mut share = button("Share", 300, y + 100, 80, 80);
        share.id = format!("{id}.0");
        c.children.push(share);
        c
    };
    let tree = group("x", vec![card("0.0", 0), card("0.1", 300)]);
    let r = audit(&tree, Some(1.0));
    assert_eq!(of(&r, Rule::DuplicateLabel), [("0.1.0", "Another control (0.0.0) has the same label \"Share\"")]);
}

#[test]
fn one_cell_listed_under_two_parents_is_one_control() {
    let mut a = button("Motion", 0, 0, 300, 100);
    a.id = "0.0.0".into();
    a.native.insert("ax_id".into(), serde_json::json!("cell-1"));
    let mut b = a.clone();
    b.id = "0.1.0.0".into();
    let mut c = button("Motion", 0, 0, 300, 100);
    c.id = "0.2".into();
    c.bounds = Some(Bounds { x: 0, y: 500, width: 300, height: 100 });
    c.native.insert("ax_id".into(), serde_json::json!("cell-1"));
    let tree = group("0", vec![group("0.0", vec![a]), group("0.1", vec![group("0.1.0", vec![b])]), c]);
    assert_eq!(audit(&tree, Some(1.0)).summary[&Rule::DuplicateLabel], 0);
}

#[test]
fn a_pinned_header_listed_after_its_scroller_is_not_a_jump() {
    let mut scroller = group("0.0", vec![text("a", 100), text("b", 300)]);
    scroller.role = Role::ScrollView;
    scroller.bounds = Some(Bounds { x: 0, y: 0, width: 400, height: 1000 });
    let mut header = text("0.1", 20);
    header.role = Role::Heading;
    let r = audit(&group("0", vec![scroller, header]), Some(1.0));
    assert_eq!(r.summary[&Rule::FocusOrder], 0, "{:?}", r.findings);
}

#[test]
fn a_back_button_listed_after_a_full_screen_scroller_is_still_a_jump() {
    let mut scroller = group("0.0", vec![text("a", 500), text("b", 900)]);
    scroller.role = Role::ScrollView;
    scroller.bounds = Some(Bounds { x: 0, y: 0, width: 400, height: 2000 });
    let mut back = button("Back", 0, 0, 100, 60);
    back.id = "0.1".into();
    let r = audit(&group("0", vec![scroller, back]), Some(1.0));
    assert_eq!(of(&r, Rule::FocusOrder), [("0.1", "Reading order jumps up the screen from b to this element")]);
}

#[test]
fn a_row_scrolled_out_of_its_list_is_not_audited() {
    // Two small buttons in a list (y 840 to 2340): one on screen, one scrolled up over the content
    // above the list (#4190). Only the one on screen is judged.
    let mut list = A11yNode::new(Role::List);
    list.id = "0.0".into();
    list.bounds = Some(Bounds { x: 0, y: 840, width: 1200, height: 1500 });
    list.children = vec![button("0.0.0", 60, 491, 60, 60), button("0.0.1", 60, 1000, 60, 60)];
    let mut root = A11yNode::new(Role::Application);
    root.id = "0".into();
    root.bounds = Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 });
    root.children = vec![list];
    let small = |root: &A11yNode| {
        let r = audit(root, Some(3.0));
        of(&r, Rule::TouchTargetTooSmall).into_iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(small(&root), ["0.0.0", "0.0.1"], "read as it was before #4190");
    crate::mark_clipped(&mut root);
    assert_eq!(small(&root), ["0.0.1"]);
    let mut nodes = Vec::new();
    collect(&root, &mut nodes);
    assert!(nodes.iter().all(|n| n.id != "0.0.0"), "contrast walks the same nodes");
}

/// A clickable box with no name of its own that holds `children`.
fn names_missing(children: Vec<A11yNode>) -> bool {
    let mut key = button("key", 0, 0, 400, 100);
    key.label = None;
    key.children = children;
    let mut root = A11yNode::new(Role::Application);
    root.children = vec![key];
    crate::finish(&mut root, false);
    !of(&audit(&root, Some(1.0)), Rule::MissingContentDescription).is_empty()
}

#[test]
fn a_number_names_the_key_it_is_all_of() {
    let text = |s: &str| {
        let mut n = A11yNode::new(Role::Text);
        n.label = Some(s.into());
        n
    };
    assert!(!names_missing(vec![text("7")]), "a PIN pad's key (#5139)");
    let mut wrapped = A11yNode::new(Role::Group);
    wrapped.children = vec![text("7")];
    assert!(!names_missing(vec![wrapped]));
    // Beside an icon or another text it is a count, and a glyph is no name at all.
    assert!(names_missing(vec![A11yNode::new(Role::Image), text("7")]));
    assert!(names_missing(vec![text("7"), text("\u{2022}")]));
    assert!(names_missing(vec![text("\u{2022}")]));
}
