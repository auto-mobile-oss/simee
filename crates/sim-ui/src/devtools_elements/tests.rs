use super::*;

fn node(index: usize, parent: Option<usize>, key: Option<&str>, role: &str, rect: [f32; 4]) -> Node {
    Node {
        index,
        parent,
        depth: usize::from(parent.is_some()),
        path: format!("n{index}"),
        key: key.map(str::to_owned),
        role: role.to_owned(),
        label: None,
        text: None,
        rect,
        visible: rect,
        inset: [4.0, 2.0, 4.0, 2.0],
        margin: [0.0; 4],
        clips: false,
        scroll_axes: [false, true],
        scrolled: [0.0, 30.0],
        opacity: 1.0,
        layer_opacity: 0.5,
        scale: 1.0,
        radius: 8.0,
        fill: Some(Paint { hex: "#112233ff".into(), token: Some("theme.card".into()) }),
        border: None,
        text_color: None,
        font: Some(Font {
            family: None,
            size: 13.0,
            weight: 400.0,
            line_height: 16.0,
            tracking: 0.0,
            italic: false,
            token: type_token(13.0, 400.0),
        }),
        focusable: false,
    }
}

fn tree() -> Tree {
    let mut label = node(2, Some(1), Some("save"), "button", [20.0, 20.0, 40.0, 20.0]);
    label.label = clean(Some("Save token=abc123secret"));
    Tree {
        nodes: vec![
            node(0, None, Some("root"), "region", [0.0, 0.0, 200.0, 100.0]),
            node(1, Some(0), None, "row", [10.0, 10.0, 100.0, 50.0]),
            label,
            node(3, Some(1), None, "button", [70.0, 20.0, 30.0, 20.0]),
            node(4, Some(0), Some("save"), "text", [120.0, 10.0, 0.0, 0.0]),
        ],
        truncated: false,
    }
}

#[test]
fn a_point_picks_the_deepest_topmost_element_and_nothing_outside() {
    let t = tree();
    assert_eq!(t.hit(25.0, 25.0), Some(2), "the button over its row over the root");
    assert_eq!(t.hit(65.0, 15.0), Some(1), "the row where no child is");
    assert_eq!(t.hit(150.0, 90.0), Some(0));
    assert_eq!(t.hit(500.0, 500.0), None);
    assert_eq!(t.hit(120.0, 10.0), Some(0), "an empty rect is never hit");
}

#[test]
fn a_clipped_element_is_hit_only_where_it_is_visible() {
    let mut t = tree();
    t.nodes[2].visible = [20.0, 20.0, 10.0, 20.0];
    assert_eq!(t.hit(25.0, 25.0), Some(2));
    assert_eq!(t.hit(45.0, 25.0), Some(1));
}

#[test]
fn search_reads_key_role_label_text_and_path_in_any_case() {
    let t = tree();
    assert_eq!(t.search("SAVE"), vec![2, 4]);
    assert_eq!(t.search("button"), vec![2, 3]);
    assert_eq!(t.search("n3"), vec![3]);
    assert_eq!(t.search("").len(), 5);
    assert!(t.search("nothing like this").is_empty());
}

#[test]
fn lint_finds_unkeyed_controls_and_duplicate_keys() {
    let l = tree().lint();
    assert_eq!(l.unkeyed_controls, vec!["n3"], "a row without a key is fine, a button is not");
    assert_eq!(l.duplicate_keys.get("save").map(Vec::len), Some(2));
    assert_eq!(l.duplicate_keys.len(), 1);
}

#[test]
fn the_trail_and_the_subtree_follow_the_parents() {
    let t = tree();
    assert_eq!(t.trail(2), "root/row/save");
    let sub = t.subtree(1);
    assert_eq!(sub["role"], "row");
    assert_eq!(sub["children"].as_array().map(Vec::len), Some(2));
    assert_eq!(sub["children"][0]["key"], "save");
    assert!(sub["children"][0].get("children").is_none(), "a leaf has no children field");
    assert_eq!(t.subtree(99), Value::Null);
}

#[test]
fn text_is_redacted_and_cut_as_it_is_kept() {
    let kept = clean(Some("Save token=abc123secret")).expect("kept");
    assert!(!kept.contains("abc123secret"), "{kept}");
    assert_eq!(clean(Some("")), None);
    assert_eq!(clean(None), None);
    let long = clean(Some(&"é".repeat(300))).expect("kept");
    assert_eq!(long.chars().count(), MAX_TEXT + 1);
}

#[test]
fn colors_fonts_and_radii_find_their_tokens() {
    let palette: Palette<'_> =
        &[("theme.card", [0.1, 0.2, 0.3, 1.0]), ("theme.knob", [0.1, 0.2, 0.3, 1.0]), ("theme.bg", [0.0, 0.0, 0.0, 1.0])];
    assert_eq!(token_for([0.1, 0.2, 0.3, 1.0], palette).as_deref(), Some("theme.card / theme.knob"));
    assert_eq!(token_for([0.1, 0.2, 0.31, 1.0], palette), None);
    assert_eq!(type_token(13.0, 600.0).as_deref(), Some("type_::TITLE"));
    assert_eq!(type_token(12.0, 500.0).as_deref(), Some("type_::LABEL / type_::MONO_CAPTION"));
    assert_eq!(type_token(14.0, 400.0), None);
    assert_eq!(radius_token(12.0), Some("radius::LG"));
    assert_eq!(radius_token(7.0), None);
}

#[test]
fn the_snapshot_carries_the_selected_elements_box_and_styles() {
    let t = tree();
    let snap = snapshot(&t, Some("n2"), true);
    assert_eq!((snap["count"].as_u64(), snap["inspecting"].as_bool()), (Some(5), Some(true)));
    let sel = &snap["selected"];
    assert_eq!(sel["trail"], "root/row/save");
    assert_eq!(sel["box"]["padding_and_border"], json!([4.0, 2.0, 4.0, 2.0]));
    assert_eq!(sel["box"]["scroll"]["offset"], json!([0.0, 30.0]));
    assert_eq!(sel["box"]["layer"]["layer_opacity"], 0.5);
    assert_eq!(sel["styles"]["fill"]["token"], "theme.card");
    assert_eq!(sel["styles"]["radius"]["token"], "radius::MD");
    assert_eq!(sel["styles"]["font"]["token"], "type_::BODY");
    assert!(!snap.to_string().contains("abc123secret"), "{snap}");
    assert!(snapshot(&t, Some("gone"), false)["selected"].is_null(), "a path that left the tree selects nothing");
}

#[test]
fn the_views_filter_cut_and_say_when_nothing_is_selected() {
    let t = tree();
    let snap = snapshot(&t, None, false);
    let all = elements_view(&snap, None, None).expect("view");
    assert_eq!(all["shown"], 5);
    let found = elements_view(&snap, Some("BUTTON"), Some(1)).expect("view");
    assert_eq!((found["shown"].as_u64(), found["nodes"].as_array().map(Vec::len)), (Some(2), Some(1)));
    assert!(elements_view(&json!({}), None, None).is_err());
    assert!(styles_view(&snap).expect_err("an error").contains("no element is selected"));
    let styles = styles_view(&snapshot(&t, Some("n3"), false)).expect("styles");
    assert_eq!((styles["element"]["path"].as_str(), styles["panel"].as_str()), (Some("n3"), Some("styles")));
    assert_eq!(styles["styles"]["radius"]["value"], 8.0);
}

#[test]
fn the_digest_follows_what_the_panel_shows() {
    let mut t = tree();
    let before = t.digest();
    assert_eq!(before, tree().digest());
    t.nodes[2].rect[0] += 0.2;
    assert_eq!(t.digest(), before, "a sub-point wobble is not a change");
    t.nodes[2].rect[0] += 5.0;
    assert_ne!(t.digest(), before);
}

#[test]
fn the_digest_sees_a_style_change_with_no_geometry_change() {
    let mut t = tree();
    let before = t.digest();
    t.nodes[2].fill = Some(Paint { hex: "#ffffffff".into(), token: Some("theme.knob".into()) });
    let filled = t.digest();
    assert_ne!(filled, before, "a theme toggle changes the fill");
    t.nodes[2].radius = 12.0;
    assert_ne!(t.digest(), filled);
    let r = t.digest();
    t.nodes[2].font.as_mut().expect("font").size = 14.0;
    assert_ne!(t.digest(), r);
}

#[test]
fn the_digest_tells_which_paint_slot_a_color_is_in() {
    let mut a = tree();
    let mut b = tree();
    let paint = Paint { hex: "#123456ff".into(), token: None };
    (a.nodes[2].fill, a.nodes[2].border) = (Some(paint.clone()), None);
    (b.nodes[2].fill, b.nodes[2].border) = (None, Some(paint));
    assert_ne!(a.digest(), b.digest());
}
