use super::*;
use crate::ios_ax::{Observation, Reply, Screen};
use crate::{Bounds, hit};

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

/// iOS 27.2's Settings > Accessibility read with automation mode off (#3447): every row twice.
const ACCESSIBILITY: &str = include_str!("../testdata/a11y-axserver-accessibility-ios27.2.json");

fn observe(json: &str) -> Observation {
    match crate::ios_ax::parse(json.as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(all(c));
    }
    out
}

fn key(n: &A11yNode) -> &str {
    n.native["key"].as_str().expect("every node has a key")
}

fn at(n: &A11yNode, k: &str) -> A11yNode {
    all(n).into_iter().find(|n| key(n) == k).unwrap_or_else(|| panic!("no node {k}")).clone()
}

fn boxed(role: Role, label: &str, k: &str, b: (i32, i32, i32, i32), children: Vec<A11yNode>) -> A11yNode {
    let mut n = A11yNode::new(role);
    n.label = (!label.is_empty()).then(|| label.to_owned());
    n.bounds = Some(Bounds { x: b.0, y: b.1, width: b.2, height: b.3 });
    n.native.insert("key".into(), json!(k));
    n.children = children;
    n
}

fn duplicate_of(n: &A11yNode) -> Option<&str> {
    n.native.get(DUPLICATE_OF).and_then(Value::as_str)
}

fn marked(root: &A11yNode) -> Vec<(String, String)> {
    all(root).into_iter().filter_map(|n| duplicate_of(n).map(|o| (key(n).to_owned(), o.to_owned()))).collect()
}

#[test]
fn a_row_the_list_reads_twice_is_marked_as_the_copy_of_the_scroll_views() {
    let o = observe(ACCESSIBILITY);
    let w = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("com.apple.Preferences")).expect("Settings");
    let marks = marked(&w.root);
    let row = |end: &str| {
        let found: Vec<&str> = all(&w.root).into_iter().map(key).filter(|k| k.ends_with(end)).collect();
        assert_eq!(found.len(), 1, "{end}: {found:?}");
        found[0].to_owned()
    };
    let (original, copy) = (row("/list[0]/scroll_view[0]/button#DISPLAY_AND_TEXT"), row("/list[0]/button#DISPLAY_AND_TEXT"));
    assert!(marks.contains(&(copy.clone(), original.clone())), "{marks:?}");
    // The original carries no mark, and neither does anything inside the copy: the subtree goes with it.
    assert_eq!(duplicate_of(&at(&w.root, &original)), None);
    assert!(marks.iter().all(|(c, _)| !c.starts_with(&format!("{copy}/"))), "{marks:?}");
    // Every pair is a copy marked after the element it repeats, in reading order.
    let order: Vec<&str> = all(&w.root).into_iter().map(key).collect();
    for (c, o) in &marks {
        let (ci, oi) = (order.iter().position(|k| k == c), order.iter().position(|k| k == o));
        assert!(oi < ci, "{o} is before {c}");
    }
}

/// What the helper reads of a list that holds a row in its scroll view and again itself (points, 3x):
/// the row's label is on its button and on its text. `copy` is the second one's label.
fn twice(copy: &str) -> Observation {
    let row = |label: &str| {
        json!({"class": "Cell", "type": 9, "label": label, "identifier": "ROW", "traits": 1, "frame": [16, 500, 370, 53], "children": [
            {"class": "Label", "type": 48, "label": label, "frame": [34, 512, 186, 28]}]})
    };
    let list = json!({"class": "List", "type": 26, "frame": [0, 100, 402, 700], "children": [
        {"class": "ScrollView", "type": 46, "frame": [0, 100, 402, 700], "children": [row("Display")]},
        row(copy)]});
    let json = json!({"t": "observe", "v": 1, "processes": [{"pid": 7, "bundle": "a.b", "role": "app", "tree": {
        "class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0, 0, 402, 874], "children": [list]}]}}]});
    observe(&json.to_string())
}

#[test]
fn the_pixel_of_a_twice_read_row_answers_the_original() {
    let o = twice("Display");
    let root = &o.windows[0].root;
    let (x, y) = (3 * 100, 3 * 526);
    let path = hit(root, x, y).expect("the row");
    // The copy is the later sibling, on top: it is the element the pixel is in, once passed over.
    assert_eq!(key(path.last().expect("an element")), "a.b/UIWindow[0]/list[0]/scroll_view[0]/button#ROW/text[0]");
    assert!(path.iter().all(|n| !is_duplicate(n)));
    assert_eq!(duplicate_of(&at(root, "a.b/UIWindow[0]/list[0]/button#ROW")), Some("a.b/UIWindow[0]/list[0]/scroll_view[0]/button#ROW"));
}

#[test]
fn a_row_the_list_reads_with_another_label_answers_for_itself() {
    let o = twice("Other");
    let root = &o.windows[0].root;
    assert!(marked(root).is_empty(), "{:?}", marked(root));
    let path = hit(root, 300, 1578).expect("the row");
    assert_eq!(key(path.last().expect("an element")), "a.b/UIWindow[0]/list[0]/button#ROW/text[0]");
}

#[test]
fn a_copy_that_differs_from_the_original_is_not_marked() {
    let row = |k: &str, label: &str, value: &str, text: &str| {
        let t = boxed(Role::Text, text, &format!("{k}/text[0]"), (10, 10, 50, 20), vec![]);
        let mut r = boxed(Role::Button, label, k, (0, 0, 100, 40), vec![t]);
        r.value = Some(value.to_owned());
        r
    };
    let same = A11yNode {
        children: vec![row("a", "Row", "", "Row"), row("b", "Row", "", "Row")],
        ..boxed(Role::Group, "", "root", (0, 0, 100, 100), vec![])
    };
    assert_eq!(mark_twins(&same), [("b".to_owned(), "a".to_owned())]);
    for (what, other) in [
        ("another label", row("b", "Other", "", "Row")),
        ("another value", row("b", "Row", "on", "Row")),
        ("another text", row("b", "Row", "", "Row 2")),
    ] {
        let n = A11yNode { children: vec![row("a", "Row", "", "Row"), other], ..same.clone() };
        // The texts inside, alike and in one box, are copies of each other; the rows aren't.
        assert!(mark_twins(&n).iter().all(|(c, _)| c != "b"), "{what}: {:?}", mark_twins(&n));
    }
    // One that holds more than the original isn't a copy of it.
    let mut more = row("b", "Row", "", "Row");
    more.children.push(boxed(Role::Image, "", "b/image[0]", (0, 0, 5, 5), vec![]));
    let holds = A11yNode { children: vec![row("a", "Row", "", "Row"), more], ..same.clone() };
    assert!(mark_twins(&holds).iter().all(|(c, _)| c != "b"), "{:?}", mark_twins(&holds));
    // Two elements nobody could tell apart by name aren't copies: an unlabeled pair isn't judged here.
    let bare = A11yNode {
        children: vec![boxed(Role::Group, "", "a", (0, 0, 10, 10), vec![]), boxed(Role::Group, "", "b", (0, 0, 10, 10), vec![])],
        ..same.clone()
    };
    assert_eq!(mark_twins(&bare), []);
}

#[test]
fn an_element_and_the_one_it_holds_are_not_each_others_copies() {
    let inner = boxed(Role::Button, "Save", "root/outer/inner", (0, 0, 10, 10), vec![]);
    let outer = boxed(Role::Button, "Save", "root/outer", (0, 0, 10, 10), vec![inner]);
    let root = boxed(Role::Group, "", "root", (0, 0, 10, 10), vec![outer]);
    assert_eq!(mark_twins(&root), []);
}

#[test]
fn unlabeled_leaf_siblings_of_one_type_and_box_keep_the_first() {
    let leaf = |k: &str, role, b| boxed(role, "", k, b, vec![]);
    let mut focused = leaf("focused", Role::Image, (0, 0, 10, 10));
    focused.focused = Some(true);
    let mut labeled = leaf("labeled", Role::Image, (0, 0, 10, 10));
    labeled.label = Some("Logo".into());
    let mut button = leaf("button", Role::Button, (0, 0, 10, 10));
    button.actions = vec!["click".into()];
    let root = boxed(
        Role::Group,
        "",
        "root",
        (0, 0, 100, 100),
        vec![
            leaf("first", Role::Image, (0, 0, 10, 10)),
            leaf("second", Role::Image, (0, 0, 10, 10)),
            leaf("third", Role::Image, (0, 0, 10, 10)),
            leaf("elsewhere", Role::Image, (20, 0, 10, 10)),
            leaf("other type", Role::Group, (0, 0, 10, 10)),
            focused,
            labeled,
            button,
            boxed(Role::Image, "", "holds", (0, 0, 10, 10), vec![leaf("holds/image", Role::Image, (0, 0, 10, 10))]),
        ],
    );
    assert_eq!(mark_leaf_siblings(&root), [("second".to_owned(), "first".to_owned()), ("third".to_owned(), "first".to_owned())]);
}

#[test]
fn a_text_fields_same_type_wrapper_gives_way_to_what_it_holds() {
    let field = |k: &str, kind: i64, b: (i32, i32, i32, i32), children: Vec<A11yNode>| {
        let mut n = boxed(Role::TextField, "", k, b, children);
        n.native.insert("automation_type".into(), json!(kind));
        n
    };
    let inner = boxed(Role::Text, "Hint", "f/w/text[0]", (0, 0, 50, 20), vec![]);
    // Disabled, as AutoMobile reads a wrapper that isn't clickable: the wrapper goes.
    let mut disabled = field("f/w", 49, (0, 0, 100, 40), vec![inner.clone()]);
    disabled.enabled = Some(false);
    let mut root = field("f", 49, (0, 0, 100, 40), vec![disabled]);
    collapse_text_inputs(&mut root);
    assert_eq!(root.children.iter().map(key).collect::<Vec<_>>(), ["f/w/text[0]"]);

    // What is kept: an enabled wrapper (clickable), a labeled one, a focused one, another type, and
    // a wrapper under something that isn't a text field.
    let kept = |change: &dyn Fn(&mut A11yNode)| {
        let mut w = field("f/w", 49, (0, 0, 100, 40), vec![inner.clone()]);
        w.enabled = Some(false);
        change(&mut w);
        let mut root = field("f", 49, (0, 0, 100, 40), vec![w]);
        collapse_text_inputs(&mut root);
        root.children.iter().map(|c| key(c).to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(kept(&|w| w.enabled = None), ["f/w"], "enabled");
    assert_eq!(kept(&|w| w.label = Some("Name".into())), ["f/w"], "labeled");
    assert_eq!(kept(&|w| w.identifier = Some("name".into())), ["f/w"], "identified");
    assert_eq!(kept(&|w| w.focused = Some(true)), ["f/w"], "focused");
    assert_eq!(kept(&|w| w.native.insert("automation_type".into(), json!(52)).map(drop).unwrap_or_default()), ["f/w"], "another type");
    let mut group = boxed(Role::Group, "", "g", (0, 0, 10, 10), vec![]);
    let mut w = field("g/w", 49, (0, 0, 10, 10), vec![inner]);
    w.enabled = Some(false);
    group.children = vec![w];
    collapse_text_inputs(&mut group);
    assert_eq!(group.children.iter().map(key).collect::<Vec<_>>(), ["g/w"], "only a text field's");
}

#[test]
fn the_frame_carries_the_mark_and_hit_test_skips_the_copy() {
    use crate::wire::{Node, ObserveFrame};
    let o = twice("Display");
    let read = crate::ios_wire::Read {
        device: "UDID-1",
        epoch: "e",
        seq: 1,
        captured_ns: 0,
        device_uptime_ms: 0,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    let v = crate::ios_wire::observe_frame(&o, IPHONE_17, &read);
    let f = ObserveFrame::from_value(&v).expect("typed");
    fn copies(n: &Node, out: &mut Vec<(String, String)>) {
        if let Some(o) = n.native.get(DUPLICATE_OF).and_then(Value::as_str) {
            out.push((n.key.clone(), o.to_owned()));
        }
        n.children.iter().for_each(|c| copies(c, out));
    }
    let mut marks = Vec::new();
    if let Some(r) = f.windows[0].root.as_ref() {
        copies(r, &mut marks);
    }
    assert_eq!(
        marks,
        [("list[0]/button#ROW".to_owned(), "list[0]/scroll_view[0]/button#ROW".to_owned())]
            .map(|(c, o)| (format!("a.b/UIWindow[0]/{c}"), format!("a.b/UIWindow[0]/{o}")))
    );
    let (_, n) = crate::act::hit_test(&f, 0, 300, 1578).expect("a node");
    assert_eq!(n.key, "a.b/UIWindow[0]/list[0]/scroll_view[0]/button#ROW/text[0]");
}

#[test]
fn leaf_siblings_are_grouped_by_element_type_not_role() {
    // Two element types that read as one role are two classes to AutoMobile (an image and an icon).
    let leaf = |k: &str, kind: i64| {
        let mut n = boxed(Role::Image, "", k, (0, 0, 10, 10), vec![]);
        n.native.insert("automation_type".into(), json!(kind));
        n
    };
    let root = boxed(Role::Group, "", "root", (0, 0, 100, 100), vec![leaf("image", 42), leaf("icon", 43), leaf("image again", 42)]);
    assert_eq!(mark_leaf_siblings(&root), [("image again".to_owned(), "image".to_owned())]);
}

#[test]
fn what_is_inside_a_copy_is_not_marked_on_its_own() {
    let image = |k: &str| boxed(Role::Image, "", k, (20, 520, 10, 10), vec![]);
    let row = |k: &str| boxed(Role::Group, "Row", k, (0, 500, 300, 50), vec![image(&format!("{k}/a")), image(&format!("{k}/b"))]);
    let mut root = boxed(Role::Group, "", "root", (0, 0, 400, 800), vec![row("first"), row("second")]);
    apply(&mut root);
    // The second row is the first's copy. Its two images repeat each other too, but they are the
    // copy's and go with it: only the original's own pair is marked inside.
    assert_eq!(marked(&root), [("first/b".to_owned(), "first/a".to_owned()), ("second".to_owned(), "first".to_owned())]);
}
