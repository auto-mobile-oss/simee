use super::*;

/// The Smart Stack before its widget renders text (watchOS 26.5 simulator, 187x223).
const FIRST: &str = include_str!("../testdata/xcui-debug/fixture-face-dump-smartstack.txt");
/// After a timeline reload: the widget shows `T28`.
const RELOAD: &str = include_str!("../testdata/xcui-debug/fixture-face-smartstack-after-reload.txt");
/// The stack with an `Edit` button and a `Window (Main)` line.
const WITH_EDIT: &str = include_str!("../testdata/xcui-debug/fixture-face-smartstack-with-edit.txt");
/// The same screen with no `Edit` button.
const NO_EDIT: &str = include_str!("../testdata/xcui-debug/fixture-face-smartstack-no-edit.txt");
/// The widget gallery, a row labeled `Jason's Probe`.
const GALLERY: &str = include_str!("../testdata/xcui-debug/fixture-face-gallery-long-apostrophe-row.txt");

const CELL_ID: &str = "StackCollectionViewComplicationCell -- 93A18F3B-D642-41DA-B6A4-F312ED9DB584 -- ProbeApp -- ProbeWidgetXYZ -- dev.probe.app -- dev.probe.app-dev.probe.app.widget-probe-0";

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(all(c));
    }
    out
}

fn line(text: &str) -> Line<'_> {
    parse_line(text).expect("a node line")
}

#[test]
fn the_root_is_the_application_over_the_first_windows_screen() {
    let root = parse(FIRST).expect("parses");
    assert_eq!(root.role, Role::Application);
    assert_eq!(root.label.as_deref(), Some("ClockFace"));
    assert_eq!(root.bounds, Some(Bounds { x: 0, y: 0, width: 187, height: 223 }));
    assert_eq!(root.children[0].role, Role::Group);
    assert_eq!(root.id, "0");
}

#[test]
fn the_widget_cell_keeps_its_identifier_and_frame_covering_the_fractions() {
    let root = parse(RELOAD).expect("parses");
    let cell = all(&root).into_iter().find(|n| n.identifier.as_deref() == Some(CELL_ID)).expect("the widget cell");
    // {{5.5, 110.0}, {176.0, 72.5}} is 5.5..181.5 by 110..182.5.
    assert_eq!(cell.bounds, Some(Bounds::from_corners(5, 110, 182, 183)));
    assert_eq!(cell.role, Role::ListItem);
    assert_eq!(cell.actions, ["click"]);
    assert_eq!(cell.native["type"], "Cell");
}

#[test]
fn the_reloaded_widget_text_is_read() {
    let root = parse(RELOAD).expect("parses");
    assert!(all(&root).iter().any(|n| n.role == Role::Text && n.label.as_deref() == Some("T28")));
    assert!(!all(&parse(FIRST).expect("parses")).iter().any(|n| n.label.as_deref() == Some("T28")));
}

#[test]
fn the_edit_button_is_there_with_its_center_and_absent_without_it() {
    let root = parse(WITH_EDIT).expect("parses");
    let edit = all(&root).into_iter().find(|n| n.role == Role::Button && n.label.as_deref() == Some("Edit")).expect("Edit");
    let (cx, cy) = edit.bounds.expect("parses").center();
    let screen = root.bounds.expect("parses");
    // {{46.4, 195.8}, {94.2, 20.2}} on 187x223: about x 0.5, y 0.923.
    assert!((f64::from(cx) / f64::from(screen.width) - 0.5).abs() < 0.01);
    assert!((f64::from(cy) / f64::from(screen.height) - 0.923).abs() < 0.01);
    assert!(edit.actions.contains(&"click".to_string()));
    assert!(!all(&parse(NO_EDIT).expect("parses")).iter().any(|n| n.role == Role::Button && n.label.as_deref() == Some("Edit")));
}

#[test]
fn a_window_main_line_is_dropped_as_the_reference_reader_does() {
    // `Window (Main), 0x…, {{179.0, 37.5}, {6.0, 46.5}}` has a space after the type, so it isn't a node.
    assert!(WITH_EDIT.contains("Window (Main), "));
    assert!(parse_line("    Window (Main), 0x1, {{179.0, 37.5}, {6.0, 46.5}}").is_none());
    let windows = |dump| parse(dump).expect("parses").children.iter().filter(|n| n.native["type"] == "Window").count();
    assert_eq!(windows(WITH_EDIT), WITH_EDIT.lines().filter(|l| l.trim_start().starts_with("Window,")).count());
}

#[test]
fn the_gallery_row_label_holds_its_apostrophe() {
    let root = parse(GALLERY).expect("parses");
    let nodes = all(&root);
    let row = nodes.iter().find(|n| n.identifier.as_deref() == Some("AppGroupCell -- Jason's Probe")).expect("the row");
    assert_eq!(row.label.as_deref(), Some("Jason's Probe"));
    assert!(nodes.iter().any(|n| n.role == Role::Text && n.label.as_deref() == Some("Jason's Probe")));
}

#[test]
fn every_capture_nests_by_indentation() {
    for dump in [FIRST, RELOAD, WITH_EDIT, NO_EDIT, GALLERY] {
        let root = parse(dump).expect("parses");
        let elements = dump
            .lines()
            .skip_while(|l| l.trim() != HEADER)
            .skip(1)
            .take_while(|l| l.starts_with(' '))
            .filter(|l| parse_line(l).is_some())
            .count();
        assert_eq!(root.count(), elements);
        assert!(all(&root).iter().all(|n| n.bounds.is_some()));
    }
}

#[test]
fn a_quoted_label_holds_an_apostrophe_a_comma_and_a_field_name() {
    let l = line("    Button, 0x1, {{1.0, 2.0}, {3.0, 4.0}}, label: 'It's 9, ok', Selected");
    assert_eq!((l.depth, l.kind, l.frame, l.label.as_deref()), (4, "Button", Some((1.0, 2.0, 3.0, 4.0)), Some("It's 9, ok")));
    let l = line("  StaticText, 0x1, label: 'Reading 'high', value matters', value: '7'");
    assert_eq!((l.label.as_deref(), l.value.as_deref()), (Some("Reading 'high', value matters"), Some("7")));
}

#[test]
fn a_bare_value_is_read_but_not_from_inside_a_quoted_label() {
    let l = line("  Other, 0x1, {{18.0, 443.4}, {62.7, 173.3}}, identifier: 'card:a', label: 'Files', value: Active");
    assert_eq!((l.identifier.as_deref(), l.label.as_deref(), l.value.as_deref()), (Some("card:a"), Some("Files"), Some("Active")));
    assert_eq!(line("  Other, 0x1, label: 'Files'").value, None);
    let l = line("  StaticText, 0x1, label: 'Status, value: Active'");
    assert_eq!((l.label.as_deref(), l.value), (Some("Status, value: Active"), None));
    let l = line("  Other, 0x1, label: 'Status, value: Active', value: Paused");
    assert_eq!((l.label.as_deref(), l.value.as_deref()), (Some("Status, value: Active"), Some("Paused")));
}

#[test]
fn a_label_falls_back_to_the_value_and_a_frameless_line_takes_its_parents_frame() {
    let dump = "Element subtree:\n →Application, 0x1, pid: 1\n    Window, 0x2, {{0.0, 0.0}, {10.0, 20.0}}\n      Other, label: 'inner'\n      Other, value: Active\nPath to element:\n →Application, 0x9\n";
    let root = parse(dump).expect("parses");
    let inner = &root.children[0].children;
    assert_eq!(inner.len(), 2);
    assert_eq!(inner[0].label.as_deref(), Some("inner"));
    assert_eq!(inner[0].bounds, Some(Bounds { x: 0, y: 0, width: 10, height: 20 }));
    assert_eq!((inner[1].label.as_deref(), inner[1].value.as_deref()), (Some("Active"), Some("Active")));
    // The Path section after the subtree isn't read.
    assert_eq!(root.count(), 4);
}

#[test]
fn button_cell_link_switch_and_key_are_tappable_and_the_rest_are_not() {
    for kind in ["Button", "Cell", "Link", "Switch", "Key"] {
        let n = node(&line(&format!("  {kind}, 0x1")), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(n.actions, ["click"], "{kind}");
    }
    for kind in ["StaticText", "Other", "Window", "Image", "Table"] {
        assert!(node(&line(&format!("  {kind}, 0x1")), (0.0, 0.0, 1.0, 1.0)).actions.is_empty(), "{kind}");
    }
}

#[test]
fn roles_follow_the_element_type() {
    for (kind, role) in [
        ("Application", Role::Application),
        ("Button", Role::Button),
        ("Key", Role::Button),
        ("Cell", Role::ListItem),
        ("StaticText", Role::Text),
        ("Switch", Role::Switch),
        ("Link", Role::Link),
        ("TextField", Role::TextField),
        ("Window", Role::Group),
        ("Other", Role::Group),
        ("Mystery", Role::Other),
    ] {
        assert_eq!(role_for_type(kind), role, "{kind}");
    }
}

#[test]
fn a_dump_without_a_subtree_or_a_window_frame_is_refused() {
    assert!(parse("Attributes: Application").expect_err("refused").contains("window frame"));
    assert!(parse("Element subtree:\n →Application, 0x1\n    Window, 0x2\n").is_err());
}

// ---- Secure fields (#4622) -----------------------------------------------------------------------

/// A made-up password, long enough to find anywhere in a serialized tree.
const SECRET: &str = "zebra-Quartz-42";

fn dump_of(fields: &str) -> String {
    format!(
        "Element subtree:\n →Application, 0x1, pid: 7, label: 'Login'\n    Window, 0x2, {{{{0.0, 0.0}}, {{100.0, 200.0}}}}\n      {fields}\nPath to element:\n →Application, 0x9\n"
    )
}

fn secure_field(fields: &str) -> A11yNode {
    let tree = parse(&dump_of(&format!("SecureTextField, 0x3, {{{{1.0, 2.0}}, {{50.0, 20.0}}}}{fields}"))).expect("parses");
    let json = serde_json::to_string(&tree).expect("serializes");
    assert!(!json.contains(SECRET), "the secret is in the serialized tree: {json}");
    all(&tree).into_iter().find(|n| n.native.get("type") == Some(&json!("SecureTextField"))).expect("the field").clone()
}

#[test]
fn a_secure_fields_quoted_value_is_one_bullet_per_character_and_never_the_label() {
    let n = secure_field(&format!(", identifier: 'pw', value: '{SECRET}'"));
    assert_eq!(n.value.as_deref(), Some("\u{2022}".repeat(SECRET.len()).as_str()));
    assert_eq!((n.label, n.identifier.as_deref()), (None, Some("pw")), "the value is not the label's fallback");
    assert_eq!((&n.native["flags"], &n.native["automation_type"]), (&json!(["password"]), &json!(50)), "the marks every iOS reader gives");
}

#[test]
fn a_secure_fields_bare_value_is_masked_and_its_label_kept() {
    let n = secure_field(&format!(", label: 'Password', value: {SECRET}, Focused"));
    assert_eq!((n.label.as_deref(), n.value.as_deref()), (Some("Password"), Some("\u{2022}".repeat(SECRET.len()).as_str())));
}

#[test]
fn a_secure_field_counts_graphemes_and_reads_empty_when_empty_or_showing_its_placeholder() {
    assert_eq!(secure_field(", value: '👨‍👩‍👧x'").value.as_deref(), Some("\u{2022}\u{2022}"));
    assert_eq!(secure_field(", value: ''").value, None);
    assert_eq!(secure_field(", placeholderValue: 'Password'").value, None);
    assert_eq!(secure_field(", value: 'Password', placeholderValue: 'Password'").value, None, "the placeholder showing is empty");
    let typed = secure_field(&format!(", value: '{SECRET}', placeholderValue: 'Password'"));
    assert_eq!(typed.value.as_deref().map(|v| v.chars().count()), Some(SECRET.len()));
}

#[test]
fn a_fields_that_is_not_secure_keeps_its_text() {
    let tree = parse(&dump_of(&format!("TextField, 0x3, {{{{1.0, 2.0}}, {{50.0, 20.0}}}}, value: '{SECRET}'"))).expect("parses");
    let field = all(&tree).into_iter().find(|n| n.role == Role::TextField).expect("field").clone();
    assert_eq!((field.value.as_deref(), field.label.as_deref()), (Some(SECRET), Some(SECRET)));
    assert!(!field.native.contains_key("flags") && !field.native.contains_key("automation_type"));
}
