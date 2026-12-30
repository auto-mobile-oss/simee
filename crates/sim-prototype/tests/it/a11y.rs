//! The spec accessibility lint over AutoMobile's `test/fixtures/prototype-a11y` specs (copied with
//! their provenance into `testdata/prototype-a11y`, from AutoMobile at `70ee1eb20e`) and the cases
//! of its `prototypeAccessibilityLint.test.ts` that apply: the translation rules and component
//! expansion are not ported, so those cases are not either.

use serde_json::{Value, json};
use simee_prototype::a11y::{Findings, MAX_FINDINGS, Rule, lint};
use simee_prototype::{ValidationOptions, validate_value};

const CLEAN: &str = include_str!("../../testdata/prototype-a11y/clean.json");
const LOW_CONTRAST: &str = include_str!("../../testdata/prototype-a11y/low-contrast.json");
const SMALL_TOUCH_TARGET: &str = include_str!("../../testdata/prototype-a11y/small-touch-target.json");
const UNLABELED_ICON_BUTTON: &str = include_str!("../../testdata/prototype-a11y/unlabeled-control-icon-button.json");
const UNLABELED_TAP: &str = include_str!("../../testdata/prototype-a11y/unlabeled-control-tap.json");
const UNLABELED_IMAGE: &str = include_str!("../../testdata/prototype-a11y/unlabeled-image.json");
const UNLABELED_TEXT_FIELD: &str = include_str!("../../testdata/prototype-a11y/unlabeled-text-field.json");

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture JSON")
}

#[test]
fn clean_validates_and_has_no_findings() {
    let spec = parse(CLEAN);
    validate_value(&spec, &ValidationOptions::default()).expect("clean validates");
    assert_eq!(lint(&spec), Findings::default());
}

#[test]
fn each_fixture_validates_and_reports_only_its_rule_at_its_path() {
    let cases = [
        (UNLABELED_TAP, Rule::UnlabeledControl, "root.children[1]"),
        (UNLABELED_ICON_BUTTON, Rule::UnlabeledControl, "root.children[2]"),
        (UNLABELED_IMAGE, Rule::UnlabeledImage, "root.children[3]"),
        (UNLABELED_TEXT_FIELD, Rule::UnlabeledTextField, "root.children[4]"),
        (LOW_CONTRAST, Rule::LowContrast, "root.children[5]"),
        (SMALL_TOUCH_TARGET, Rule::SmallTouchTarget, "root.children[6]"),
    ];
    for (text, rule, path) in cases {
        let spec = parse(text);
        validate_value(&spec, &ValidationOptions::default()).unwrap_or_else(|error| panic!("{path}: {error:?}"));
        let found: Vec<_> = lint(&spec).findings.into_iter().map(|finding| (finding.rule, finding.path)).collect();
        assert_eq!(found, [(rule, path.to_string())]);
    }
}

fn spec(root: Value, theme: Option<Value>) -> Value {
    let mut spec = json!({"id": "lint", "window": {"placement": {"type": "fullscreen"}}, "root": root});
    if let Some(theme) = theme {
        spec["theme"] = theme;
    }
    spec
}

fn column(children: Vec<Value>) -> Value {
    json!({"type": "column", "children": children})
}

fn rules(spec: &Value) -> Vec<String> {
    lint(spec).findings.iter().map(|finding| format!("{} {}", finding.rule.as_str(), finding.path)).collect()
}

#[test]
fn a_transition_without_visible_when_is_flagged_but_not_on_a_stack() {
    let root = column(vec![
        json!({"type": "text", "text": "a", "transition": "fade"}),
        json!({"type": "text", "text": "b", "transition": "fade", "visibleWhen": {"key": "k", "equals": "x"}}),
        json!({"type": "text", "text": "c"}),
    ]);
    assert_eq!(rules(&spec(root, None)), ["transition-without-visible-when root.children[0]"]);
    let stack = json!({"type": "stack", "id": "s", "start": "a", "transition": "slide", "screens": {}});
    assert!(rules(&spec(stack, None)).is_empty());
}

#[test]
fn an_interactive_node_without_any_name_is_unlabeled() {
    let root = column(vec![
        json!({"type": "iconButton", "icon": "close"}),
        json!({"type": "iconButton", "icon": "close", "contentDescription": "Close"}),
        json!({"type": "box", "onTap": [{"type": "emit", "name": "x"}], "child": {"type": "icon", "name": "add"}}),
        json!({"type": "row", "onTap": [{"type": "emit", "name": "y"}], "children": [{"type": "text", "text": "Open"}]}),
        json!({"type": "switch", "stateKey": "on"}),
        json!({"type": "fab", "icon": "add", "label": "New"}),
    ]);
    assert_eq!(
        rules(&spec(root, None)),
        ["unlabeled-control root.children[0]", "unlabeled-control root.children[2]", "unlabeled-control root.children[4]"]
    );
}

#[test]
fn only_an_exposed_image_or_icon_needs_a_description() {
    let root = column(vec![
        json!({"type": "image", "asset": "hero"}),
        json!({"type": "image", "asset": "hero", "testTag": "hero"}),
        json!({"type": "icon", "name": "star", "testTag": "star", "contentDescription": "Starred"}),
    ]);
    assert_eq!(rules(&spec(root, None)), ["unlabeled-image root.children[1]"]);
}

#[test]
fn text_fields_need_a_label_placeholder_or_description() {
    let root = column(vec![
        json!({"type": "textField", "stateKey": "email"}),
        json!({"type": "textField", "stateKey": "name", "placeholder": "Name"}),
        json!({"type": "searchBar", "stateKey": "q"}),
    ]);
    assert_eq!(rules(&spec(root, None)), ["unlabeled-text-field root.children[0]", "unlabeled-text-field root.children[2]"]);
}

#[test]
fn an_authored_tap_target_under_48dp_is_small_and_layout_sizes_are_not_checked() {
    let root = column(vec![
        json!({"type": "iconButton", "icon": "close", "contentDescription": "Close", "style": {"width": {"dp": 32}, "height": {"dp": 32}}}),
        json!({"type": "button", "label": "OK", "style": {"height": {"dp": 48}}}),
        json!({"type": "button", "label": "Go", "style": {"width": "fill"}}),
        json!({"type": "box", "style": {"width": {"dp": 10}}}),
    ]);
    let found = lint(&spec(root, None)).findings;
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].rule, found[0].path.as_str(), found[0].value, found[0].minimum),
        (Rule::SmallTouchTarget, "root.children[0]", Some(32.0), Some(48.0))
    );
}

#[test]
fn text_contrast_is_checked_against_the_resolved_background_in_both_modes() {
    let root = column(vec![
        json!({"type": "text", "text": "Faint", "style": {"color": "#BBBBBB"}}),
        json!({"type": "text", "text": "Body", "style": {"color": "onSurface"}}),
        json!({"type": "box", "style": {"background": {"light": "#FFFFFF", "dark": "#333333"}},
               "child": {"type": "text", "text": "Grey", "style": {"color": "#777777"}}}),
    ]);
    let found = lint(&spec(root, None)).findings;
    let summary: Vec<_> =
        found.iter().map(|f| format!("{} {} {}", f.path, f.mode.expect("set").as_str(), f.minimum.expect("set"))).collect();
    // #777777 is 4.48:1 on white and 2.82:1 on #333333.
    assert_eq!(summary, ["root.children[0] light 4.5", "root.children[2].child light 4.5", "root.children[2].child dark 4.5"]);
    assert!(found[0].value.expect("set") < 4.5);
    assert_eq!(found[1].value, Some(4.48));
    assert_eq!(found[2].value, Some(2.82));
}

#[test]
fn large_text_needs_3_and_a_pinned_mode_checks_only_that_mode() {
    // #8A8A8A is about 3.3:1 on the light baseline surface: enough for large text only.
    let large = json!({"type": "text", "text": "Title", "style": {"color": "#8A8A8A", "textSize": 28}});
    assert!(rules(&spec(large, None)).is_empty());
    let small = json!({"type": "text", "text": "Title", "style": {"color": "#8A8A8A"}});
    assert_eq!(rules(&spec(small, None)), ["low-contrast root"]);
    let white = json!({"type": "text", "text": "x", "style": {"color": "#FFFFFF"}});
    assert!(lint(&spec(white.clone(), Some(json!({"mode": "dark"})))).findings.is_empty());
    let modes: Vec<_> = lint(&spec(white, Some(json!({"mode": "light"})))).findings.iter().map(|f| f.mode.expect("set").as_str()).collect();
    assert_eq!(modes, ["light"]);
}

#[test]
fn role_overrides_apply_and_a_seeded_scheme_leaves_other_roles_unchecked() {
    let text = json!({"type": "text", "text": "x", "style": {"color": "primary"}});
    assert_eq!(rules(&spec(text.clone(), Some(json!({"mode": "light", "colors": {"primary": "#FAFAFA"}})))), ["low-contrast root"]);
    assert!(rules(&spec(text, Some(json!({"mode": "light", "colors": {"seed": "#FAFAFA"}})))).is_empty());
}

#[test]
fn an_unknown_background_is_skipped() {
    let faint = json!({"type": "text", "text": "x", "style": {"color": "#EEEEEE"}});
    let root = column(vec![
        json!({"type": "box", "style": {"gradient": {"type": "linear", "stops": [{"color": "#000000"}, {"color": "#FFFFFF"}]}}, "child": faint.clone()}),
        json!({"type": "card", "children": [faint]}),
    ]);
    assert!(rules(&spec(root, Some(json!({"mode": "light"})))).is_empty());
}

#[test]
fn findings_are_capped_with_the_total_kept() {
    let many = column((0..MAX_FINDINGS + 5).map(|_| json!({"type": "iconButton", "icon": "close"})).collect());
    let result = lint(&spec(many, None));
    assert_eq!((result.findings.len(), result.total), (MAX_FINDINGS, MAX_FINDINGS + 5));
    assert_eq!(lint(&spec(json!({"type": "text", "text": "fine"}), None)), Findings::default());
}

#[test]
fn semantics_labels_name_controls_and_headings_need_descendant_text() {
    let root = column(vec![
        json!({"type": "iconButton", "icon": "close", "semantics": {"label": "Close"}}),
        json!({"type": "image", "testTag": "image", "semantics": {"label": "Photo"}}),
        json!({"type": "textField", "semantics": {"label": "Name"}}),
        json!({"type": "box", "semantics": {"heading": true}, "child": {"type": "text", "text": "Title"}}),
        json!({"type": "box", "semantics": {"heading": true, "label": "Title"}}),
        json!({"type": "box", "semantics": {"heading": true}}),
    ]);
    assert_eq!(rules(&spec(root, None)), ["empty-heading root.children[5].semantics.heading"]);
}

#[test]
fn whitespace_spans_do_not_name_an_empty_heading() {
    let root = json!({"type": "text", "spans": [{"text": " "}], "semantics": {"heading": true}});
    assert_eq!(rules(&spec(root, None)), ["empty-heading root.semantics.heading"]);
}

#[test]
fn a_spec_with_components_is_unchecked_not_partly_linted() {
    let mut with = spec(column(vec![json!({"type": "use", "component": "close", "props": {}})]), None);
    with["components"] = json!({"close": {"root": {"type": "iconButton", "icon": "close"}}});
    assert_eq!(lint(&with), Findings { unchecked: Some("components"), ..Findings::default() });
}

#[test]
fn a_finding_serializes_with_only_the_fields_it_has() {
    let found = lint(&spec(json!({"type": "iconButton", "icon": "x"}), None));
    let value = serde_json::to_value(&found).expect("set");
    assert_eq!(value["findings"][0]["rule"], "unlabeled-control");
    assert!(value["findings"][0].get("mode").is_none());
    assert!(value.get("unchecked").is_none());
}
