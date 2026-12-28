use super::*;

/// A node with a box, in reading order by `y`.
fn n(role: Role, label: &str, y: i32, actions: &[&str], children: Vec<A11yNode>) -> A11yNode {
    let mut node = A11yNode::new(role);
    node.label = (!label.is_empty()).then(|| label.to_owned());
    node.bounds = Some(Bounds { x: 0, y, width: 100, height: 40 });
    node.actions = actions.iter().map(|a| (*a).to_owned()).collect();
    node.children = children;
    node
}

fn root(children: Vec<A11yNode>) -> A11yNode {
    n(Role::Group, "", 0, &[], children)
}

/// The label and role of the node a press on the node labeled `label` goes to.
fn goes_to(tree: &A11yNode, label: &str) -> Option<(Option<String>, Role, Why)> {
    let named = tree.walk_all().into_iter().find(|x| x.label.as_deref() == Some(label)).expect("a node with that label");
    owner_of(tree, named).map(|(o, why)| (o.label.clone(), o.role, why))
}

impl A11yNode {
    fn walk_all(&self) -> Vec<&A11yNode> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk_all());
        }
        out
    }
}

#[test]
fn a_node_that_does_something_is_its_own_owner() {
    let tree = root(vec![n(Role::Button, "Save", 0, &["click"], vec![]), n(Role::Group, "Row", 40, &["click"], vec![])]);
    assert_eq!(goes_to(&tree, "Save"), None);
    assert_eq!(goes_to(&tree, "Row"), None, "a click action is enough");
}

#[test]
fn a_label_inside_a_control_goes_to_the_nearest_control() {
    let tree = root(vec![n(
        Role::ListItem,
        "",
        0,
        &["click"],
        vec![n(Role::Button, "General", 0, &["click"], vec![n(Role::Text, "General", 0, &[], vec![]), n(Role::Image, "", 0, &[], vec![])])],
    )]);
    let text = tree.walk_all().into_iter().find(|x| x.role == Role::Text).expect("text");
    let (owner, why) = owner_of(&tree, text).expect("owner");
    assert_eq!((owner.role, why), (Role::Button, Why::Ancestor), "the nearest one, not the row around it");
}

#[test]
fn a_label_nothing_holds_goes_nowhere() {
    let tree = root(vec![n(Role::Text, "Version 1.0", 0, &[], vec![]), n(Role::Button, "OK", 40, &["click"], vec![])]);
    assert_eq!(goes_to(&tree, "Version 1.0"), None);
}

#[test]
fn the_text_drawn_right_before_an_unlabeled_switch_labels_it() {
    // `Row { Text("Airplane Mode"); Toggle() }`: the helper gives the switch no label of its own.
    let mut switch = n(Role::Switch, "", 40, &[], vec![]);
    switch.checked = Some(false);
    let tree = root(vec![n(Role::Group, "", 0, &[], vec![n(Role::Text, "Airplane Mode", 0, &[], vec![]), switch])]);
    let (owner, why) = owner_of(&tree, tree.walk_all()[2]).expect("owner");
    assert_eq!((owner.role, why), (Role::Switch, Why::Label));
    // The same press by number.
    assert_eq!(press_owner(&tree, 2), Some((3, Why::Label)));
    assert_eq!(labeled_controls(&tree), vec![None, None, Some(3), None]);
}

#[test]
fn a_slider_is_labeled_the_same_way() {
    let tree = root(vec![n(Role::Text, "Brightness", 0, &[], vec![]), n(Role::Slider, "", 40, &["increment", "decrement"], vec![])]);
    assert_eq!(goes_to(&tree, "Brightness"), Some((None, Role::Slider, Why::Label)));
}

#[test]
fn the_outermost_text_that_ends_right_before_the_control_is_its_label() {
    // `Text` inside a labeled group that ends right before the switch: the group is outermost.
    let mut switch = n(Role::Switch, "", 80, &[], vec![]);
    switch.checked = Some(true);
    let tree = root(vec![n(Role::Group, "Wi-Fi row", 0, &[], vec![n(Role::Text, "Wi-Fi", 0, &[], vec![])]), switch]);
    assert_eq!(goes_to(&tree, "Wi-Fi row"), Some((None, Role::Switch, Why::Label)));
    assert_eq!(goes_to(&tree, "Wi-Fi"), None, "only the outermost labels it");
}

#[test]
fn a_control_with_a_label_of_its_own_takes_none() {
    let mut switch = n(Role::Switch, "Wi-Fi", 40, &[], vec![]);
    switch.checked = Some(true);
    let tree = root(vec![n(Role::Text, "Wi-Fi", 0, &[], vec![]), switch]);
    let text = tree.walk_all()[1];
    assert_eq!(owner_of(&tree, text).map(|(_, why)| why), None);
}

#[test]
fn a_control_inside_a_labeled_node_takes_none() {
    let mut switch = n(Role::Switch, "", 40, &[], vec![]);
    switch.checked = Some(true);
    let tree = root(vec![n(Role::Text, "Intro", 0, &[], vec![]), n(Role::Group, "Wi-Fi", 40, &[], vec![switch])]);
    assert_eq!(goes_to(&tree, "Intro"), None, "the group's label is the switch's");
}

#[test]
fn a_label_after_a_switch_is_its_trailing_label_and_labels_no_later_switch() {
    // `Row { Switch(); Text("A") }, Row { Switch() }`: "A" belongs to the first switch's row.
    let mut a = n(Role::Switch, "", 0, &[], vec![]);
    a.checked = Some(true);
    let mut b = n(Role::Switch, "", 80, &[], vec![]);
    b.checked = Some(false);
    let tree = root(vec![a, n(Role::Text, "A", 40, &[], vec![]), b]);
    assert_eq!(goes_to(&tree, "A"), None);
    assert_eq!(labeled_controls(&tree), vec![None; 4]);
}

#[test]
fn a_label_in_the_plain_wrapper_after_a_switch_is_a_trailing_label_too() {
    let mut a = n(Role::Switch, "", 0, &[], vec![]);
    a.checked = Some(true);
    let mut b = n(Role::Switch, "", 80, &[], vec![]);
    b.checked = Some(false);
    let wrapper = n(Role::Group, "", 40, &[], vec![n(Role::Group, "", 40, &[], vec![n(Role::Text, "A", 40, &[], vec![])])]);
    let tree = root(vec![a, wrapper, b]);
    assert_eq!(goes_to(&tree, "A"), None);
}

#[test]
fn a_label_inside_a_control_row_is_that_rows_not_the_switches() {
    let mut switch = n(Role::Switch, "", 40, &[], vec![]);
    switch.checked = Some(true);
    let tree = root(vec![n(Role::ListItem, "", 0, &["click"], vec![n(Role::Text, "Wi-Fi", 0, &[], vec![]), switch])]);
    let text = tree.walk_all()[2];
    assert_eq!(owner_of(&tree, text).map(|(o, why)| (o.role, why)), Some((Role::ListItem, Why::Ancestor)));
}

#[test]
fn a_node_with_no_box_is_not_a_label_and_the_wrapper_around_it_does_not_split_it() {
    let mut switch = n(Role::Switch, "", 40, &[], vec![]);
    switch.checked = Some(true);
    let mut bare = n(Role::Group, "", 0, &[], vec![n(Role::Text, "Mode", 0, &[], vec![])]);
    bare.bounds = None;
    let tree = root(vec![bare, switch]);
    assert_eq!(goes_to(&tree, "Mode"), Some((None, Role::Switch, Why::Label)));
    let mut boxless = n(Role::Text, "Mode", 0, &[], vec![]);
    boxless.bounds = None;
    let mut switch = n(Role::Switch, "", 40, &[], vec![]);
    switch.checked = Some(true);
    let tree = root(vec![boxless, switch]);
    assert_eq!(goes_to(&tree, "Mode"), None, "no box, no label");
}

#[test]
fn an_owner_has_a_box_as_the_resolvers_does() {
    // A row's button that has no box (a wrapper iOS gives none) is passed over for the one around it.
    let mut boxless = n(Role::Button, "Inner", 0, &["click"], vec![n(Role::Text, "General", 0, &[], vec![])]);
    boxless.bounds = None;
    let tree = root(vec![n(Role::ListItem, "", 0, &["click"], vec![boxless])]);
    let text = tree.walk_all()[3];
    assert_eq!(owner_of(&tree, text).map(|(o, why)| (o.role, why)), Some((Role::ListItem, Why::Ancestor)));
    // With no box anywhere above, nothing owns it: the node is pressed where it is.
    let mut only = n(Role::Button, "Inner", 0, &["click"], vec![n(Role::Text, "General", 0, &[], vec![])]);
    only.bounds = None;
    let tree = root(vec![only]);
    assert_eq!(owner_of(&tree, tree.walk_all()[2]), None);
}
