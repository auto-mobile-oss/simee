use super::*;

const FORM_API36: &str = include_str!("../testdata/a11y-uiautomator-api36-form.xml");
const SETTINGS_API34: &str = include_str!("../testdata/a11y-uiautomator-api34-settings.xml");
const FORM_IOS: &str = include_str!("../testdata/a11y-ax-form-ios27.2.json");

fn android_form() -> A11yNode {
    uiautomator::parse(FORM_API36).expect("form dump")
}

fn ios_form() -> A11yNode {
    // The simulator's iPhone 17 is 402 x 874 points at 3x.
    ax::convert(&serde_json::from_str(FORM_IOS).expect("ax json"), 3.0)
}

fn find_label<'a>(n: &'a A11yNode, label: &str) -> &'a A11yNode {
    flat_refs(n).into_iter().find(|n| n.label.as_deref() == Some(label)).unwrap_or_else(|| panic!("no element labeled {label}"))
}

fn flat_refs(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(flat_refs(c));
    }
    out
}

#[test]
fn uiautomator_form_maps_roles_labels_and_flags() {
    let root = android_form();
    assert_eq!(root.role, Role::Application);
    assert_eq!(root.native["package"], "dev.simee.a11yperf");
    assert_eq!(root.bounds, Some(Bounds { x: 0, y: 0, width: 1080, height: 2400 }));

    let toggle = find_label(&root, "Toggle me");
    assert_eq!(
        (toggle.role, toggle.checked, toggle.identifier.as_deref()),
        (Role::Switch, Some(true), Some("dev.simee.a11yperf:id/toggle"))
    );
    assert_eq!(toggle.actions, ["click"]);
    assert_eq!(toggle.heading, None, "uiautomator has no heading flag");

    let small = find_label(&root, "Small button");
    assert_eq!((small.role, small.enabled, small.value.as_deref()), (Role::Button, Some(false), None));

    let field = flat_refs(&root).into_iter().find(|n| n.role == Role::TextField).expect("field");
    assert_eq!((field.label.as_deref(), field.hint.as_deref(), field.focused), (None, Some("Your name"), Some(true)));
    assert_eq!(field.actions, ["click", "long_click"]);
}

#[test]
fn unlabeled_image_button_keeps_its_naf_mark() {
    let root = android_form();
    let icon = flat_refs(&root).into_iter().find(|n| n.identifier.as_deref().is_some_and(|i| i.ends_with("icon_button"))).expect("icon");
    assert_eq!((icon.role, icon.label.as_deref()), (Role::Button, None));
    assert_eq!(icon.native["NAF"], true);
}

#[test]
fn android_reading_order_is_top_to_bottom_then_left_to_right() {
    let root = android_form();
    // The dump lists the switch (index 3) before the title; reading order puts the title first.
    let labels: Vec<_> = flat_refs(&root).into_iter().filter_map(|n| n.label.as_deref()).collect();
    assert_eq!(labels, ["Form title", "low contrast text", "Small button", "Toggle me"]);
    // Same row: left before right (the unlabeled 144 px button at x=60, the small one at x=240).
    let row: Vec<_> =
        flat_refs(&root).into_iter().filter(|n| n.bounds.is_some_and(|b| b.y == 470)).map(|n| n.bounds.expect("present").x).collect();
    assert_eq!(row, [60, 240]);
    let orders: Vec<u32> = flat_refs(&root).into_iter().map(|n| n.order).collect();
    assert_eq!(orders, (0..orders.len() as u32).collect::<Vec<_>>());
    assert_eq!(root.id, "0");
    assert!(root.children[0].children[0].id.starts_with("0.0.0"));
}

#[test]
fn settings_dump_lists_rows_in_screen_order_with_html_entities_decoded() {
    let root = uiautomator::parse(SETTINGS_API34).expect("settings");
    let labels: Vec<_> = flat_refs(&root).into_iter().filter_map(|n| n.label.as_deref()).collect();
    assert_eq!(labels, ["Connected devices", "Network & internet"]);
    let list = flat_refs(&root).into_iter().find(|n| n.role == Role::List).expect("list");
    assert_eq!(list.actions, ["scroll"]);
    // A clickable row holding a label is a group that can be clicked, not a button.
    let row = &list.children[0];
    assert_eq!((row.role, row.actions.as_slice()), (Role::Group, ["click".to_string()].as_slice()));
}

#[test]
fn dump_with_a_trailing_status_line_still_parses() {
    let text = format!("{FORM_API36}UI hierarchy dumped to: /dev/tty\n");
    assert_eq!(uiautomator::parse(&text).expect("parse").count(), android_form().count());
    assert!(uiautomator::parse("ERROR: could not get idle state.").is_err());
    assert!(uiautomator::parse("<hierarchy rotation=\"0\"><node").is_err());
}

#[test]
fn bounds_text_is_parsed_and_junk_refused() {
    assert_eq!(uiautomator::parse_bounds("[-10,5][100,60]"), Some(Bounds { x: -10, y: 5, width: 110, height: 55 }));
    assert_eq!(uiautomator::parse_bounds("[1,2][3]"), None);
    assert_eq!(uiautomator::parse_bounds(""), None);
}

#[test]
fn ios_tree_maps_roles_and_scales_points_to_pixels() {
    let root = ios_form();
    assert_eq!(root.bounds, Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }));
    let title = &root.children[0];
    assert_eq!((title.role, title.heading), (Role::Heading, Some(true)));
    assert_eq!(title.bounds, Some(Bounds { x: 60, y: 240, width: 900, height: 120 }));
    let toggle = find_label(&root, "Toggle me");
    assert_eq!((toggle.role, toggle.checked, toggle.value.as_deref()), (Role::Switch, Some(true), None));
    assert_eq!(toggle.native["ax_value"], "1");
    let small = find_label(&root, "S");
    assert_eq!(small.actions, ["press"]);
    assert_eq!(small.bounds.map(|b| b.center()), Some((285, 555)));
    let field = &root.children[4];
    assert_eq!((field.role, field.value.as_deref(), field.hint.as_deref()), (Role::TextField, None, Some("Your name")));
    // Read order is the device's own.
    assert_eq!(flat_refs(&root).iter().map(|n| n.order).collect::<Vec<_>>(), (0..7).collect::<Vec<_>>());
}

#[test]
fn both_platforms_agree_on_the_form_controls() {
    let (a, i) = (android_form(), ios_form());
    let (android_toggle, ios_toggle) = (find_label(&a, "Toggle me"), find_label(&i, "Toggle me"));
    assert_eq!((android_toggle.role, android_toggle.checked), (ios_toggle.role, ios_toggle.checked));
    let count = |n: &A11yNode, r: Role| flat_refs(n).iter().filter(|n| n.role == r).count();
    for role in [Role::Button, Role::TextField, Role::Switch] {
        assert_eq!(count(&a, role), count(&i, role), "{role:?}");
    }
}

#[test]
fn ax_action_names_are_snake_case_and_custom_ones_keep_their_name() {
    assert_eq!(ax::action_name("AXPress"), "press");
    assert_eq!(ax::action_name("AXScrollDownByPage"), "scroll_down_by_page");
    assert_eq!(ax::action_name("Name:Delete\nTarget:0x0\nSelector:(null)"), "Delete");
    assert_eq!(ax::role_for("AXMystery", None), Role::Other);
    assert_eq!(ax::role_for("AXRadioButton", Some("AXTabButton")), Role::Tab);
}

#[test]
fn ax_frames_that_are_not_finite_have_no_bounds() {
    let e = ax::AxElement {
        role: "AXButton".into(),
        frame: Some(ax::AxFrame { x: f64::NAN, y: 0.0, width: 1.0, height: 1.0 }),
        ..Default::default()
    };
    assert_eq!(ax::convert(&e, 3.0).bounds, None);
}

#[test]
fn hit_returns_the_deepest_element_and_its_ancestors() {
    let root = android_form();
    let (x, y) = find_label(&root, "Toggle me").bounds.expect("present").center();
    let path = hit(&root, x, y).expect("hit");
    assert_eq!(path.last().expect("present").label.as_deref(), Some("Toggle me"));
    assert_eq!(path.first().expect("present").id, "0");
    assert!(path.windows(2).all(|w| w[1].id.starts_with(&w[0].id)));
    // On the layout but not on a control: the container, not the switch.
    let container = hit(&root, 5, 100).expect("container");
    assert_eq!(container.last().expect("present").role, Role::Group);
    assert!(hit(&root, 5000, 5).is_none());
    assert!(hit(&root, -1, 5).is_none());
}

#[test]
fn hit_prefers_the_later_sibling_where_boxes_overlap() {
    let mut parent = A11yNode::new(Role::Group);
    parent.bounds = Some(Bounds { x: 0, y: 0, width: 100, height: 100 });
    for label in ["under", "over"] {
        let mut c = A11yNode::new(Role::Button);
        c.label = Some(label.into());
        c.bounds = Some(Bounds { x: 10, y: 10, width: 50, height: 50 });
        parent.children.push(c);
    }
    finish(&mut parent, false);
    assert_eq!(hit(&parent, 20, 20).expect("present").last().expect("present").label.as_deref(), Some("over"));
    // The right and bottom edges are outside.
    assert_eq!(hit(&parent, 60, 20).expect("present").last().expect("present").role, Role::Group);
}

/// A bare container drawn over the content (iOS's floating bar container is the size of the
/// screen, its search field at the bottom, #2746) doesn't take the hit from a control under it;
/// with no control under the pixel either, the deepest container still answers.
#[test]
fn hit_passes_through_a_bare_container_over_a_control() {
    let boxed = |role: Role, label: Option<&str>, b: (i32, i32, i32, i32), children: Vec<A11yNode>| {
        let mut n = A11yNode::new(role);
        n.label = label.map(str::to_owned);
        n.bounds = Some(Bounds { x: b.0, y: b.1, width: b.2, height: b.3 });
        n.children = children;
        n
    };
    let row = boxed(Role::Button, Some("General"), (0, 40, 100, 10), vec![]);
    let list = boxed(Role::Group, None, (0, 0, 100, 100), vec![row]);
    let field = boxed(Role::TextField, Some("Search"), (0, 90, 100, 10), vec![]);
    let mut floating = boxed(Role::Group, None, (0, 0, 100, 100), vec![field]);
    // An identifier alone doesn't make a container something a person reads (Safari's).
    floating.identifier = Some("CapsuleViewController".into());
    let mut root = boxed(Role::Application, None, (0, 0, 100, 100), vec![list, floating]);
    finish(&mut root, false);
    let label = |x, y| hit(&root, x, y).and_then(|p| p.last().and_then(|n| n.label.clone()));
    assert_eq!(label(50, 45).as_deref(), Some("General"), "under the bare container");
    assert_eq!(label(50, 95).as_deref(), Some("Search"), "the container's own control");
    let empty = hit(&root, 50, 20).expect("inside the root");
    assert_eq!(empty.last().map(|n| n.id.as_str()), Some("0.1"), "no control: the topmost container, as before");
}

#[test]
fn trim_removes_the_deepest_nodes_first_and_counts_them() {
    let mut root = android_form();
    let total = root.count();
    assert_eq!(total, 9);
    let removed = trim(&mut root, 6);
    assert_eq!(removed, 3);
    assert_eq!(root.count(), 6);
    // Three of the six leaves at depth 2 (the controls) went, later ones first, before any container.
    assert!(flat_refs(&root).iter().all(|n| n.role == Role::Group || n.role == Role::Application || n.children.is_empty()));
    assert_eq!(trim(&mut root, 100), 0);
    let removed = trim(&mut root, 1);
    assert_eq!((root.count(), removed), (1, 5));
}

#[test]
fn trim_keeps_ids_of_what_remains() {
    let mut root = android_form();
    let before = find_label(&root, "Form title").id.clone();
    trim(&mut root, 9);
    assert_eq!(find_label(&root, "Form title").id, before);
    assert!(find(&root, &before).is_some());
}

#[test]
fn interactive_only_keeps_controls_and_the_path_to_them() {
    let mut root = ios_form();
    assert!(retain_interactive(&mut root));
    let labels: Vec<_> = flat_refs(&root).into_iter().filter_map(|n| n.label.as_deref()).collect();
    assert_eq!(labels, ["RL14", "S", "Toggle me"]);
    assert_eq!(root.children.len(), 4);
    let mut empty = A11yNode::new(Role::Text);
    assert!(!retain_interactive(&mut empty));
}

#[test]
fn flat_form_lists_each_node_with_its_parent_and_no_children() {
    let flat = flatten(&android_form());
    assert_eq!(flat.len(), 9);
    assert_eq!(flat[0].parent, None);
    assert_eq!(flat[1].parent.as_deref(), Some("0"));
    assert!(flat.iter().all(|f| f.node.children.is_empty()));
    let json = serde_json::to_value(&flat[1]).expect("present");
    assert_eq!(json["parent"], "0");
    assert_eq!(json["role"], "group");
    assert!(json.get("children").is_none());
    assert_eq!(json["heading"], serde_json::Value::Null);
}

#[test]
fn node_round_trips_through_json() {
    let root = android_form();
    let text = serde_json::to_string(&root).expect("present");
    assert_eq!(serde_json::from_str::<A11yNode>(&text).expect("present"), root);
}

#[test]
fn retain_package_keeps_that_apps_windows_and_names_the_others_when_none_match() {
    let mut root = android_form();
    let mut keyboard = A11yNode::new(Role::Group);
    keyboard.native.insert("package".into(), "com.android.inputmethod".into());
    keyboard.bounds = Some(Bounds { x: 0, y: 1500, width: 1080, height: 900 });
    root.children.push(keyboard);
    finish(&mut root, false);
    assert_eq!(root.children.len(), 2);
    let mut other = root.clone();
    assert!(retain_package(&mut other, "dev.simee.a11yperf").is_ok());
    assert_eq!(other.children.len(), 1);
    assert_eq!(other.count(), 9);
    let why = retain_package(&mut root, "nope").expect_err("no such app");
    assert_eq!(why, ["dev.simee.a11yperf", "com.android.inputmethod"]);
    assert_eq!(root.children.len(), 2, "nothing was removed");
}

#[test]
fn bounds_intersect_only_when_they_share_area() {
    let b = Bounds { x: 10, y: 10, width: 10, height: 10 };
    assert!(b.intersects(&Bounds { x: 19, y: 19, width: 5, height: 5 }));
    assert!(b.intersects(&Bounds { x: 0, y: 0, width: 100, height: 100 }));
    // Touching edges, a gap, and an empty box share nothing.
    assert!(!b.intersects(&Bounds { x: 20, y: 10, width: 5, height: 5 }));
    assert!(!b.intersects(&Bounds { x: 10, y: 20, width: 5, height: 5 }));
    assert!(!b.intersects(&Bounds { x: 0, y: 0, width: 10, height: 10 }));
    assert!(!b.intersects(&Bounds { x: 12, y: 12, width: 0, height: 5 }));
    assert!(!b.intersects(&Bounds { x: i32::MAX, y: 0, width: i32::MAX, height: 5 }));
}
