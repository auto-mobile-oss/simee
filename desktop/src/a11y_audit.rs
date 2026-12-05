//! #2026: the accessibility tree of every headless scene, checked for what Accessibility Insights'
//! automated checks and a screen reader trip over on Windows (UI Automation) and elsewhere:
//! an interactive element with no name, an icon-only button with no label, a toggle exposed as a
//! plain button, and a list item with no position. Rune builds the same tree `--tree` prints and
//! `accesskit_windows` serves, so a regression shows here without Narrator.
//!
//! What the walk can't tell stays in [`ALLOWED`], each with its reason and the file to fix.

use rune::accesskit::{Node, NodeId, Role, TreeUpdate};
use rune::{Env, Runtime};
use std::collections::HashMap;

use crate::host_terms::Host;
use crate::{State, popout, scene_sets, view};

/// A finding the walk tolerates: the scene (or `*` for every one), the element's key and the check
/// that fired. The reason and the TODO name the file that owns the fix.
type Allowed = (&'static str, &'static str, Check);

/// The checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    /// An interactive element whose name is empty.
    Unnamed,
    /// A toggle (by its key) exposed as a plain button, with no toggled state.
    ToggleAsButton,
    /// A list item, tab or option with no position in its set.
    NoPosition,
}

/// Findings in files another lane owns (panes.rs, popout.rs, settings_window.rs, new_device.rs,
/// main.rs, windows.rs, split_view.rs, icons.rs, type_ramp.rs): listed, not fixed here.
///
/// A key ending in `*` matches by prefix.
const ALLOWED: &[Allowed] = &[
    // The split pane's body is a press target (focus this pane) with no name of its own.
    // TODO(split_view.rs, another lane's): `pane_body` gives it `.label("<device name> screen")`.
    ("*", "pane-body-*", Check::Unnamed),
    // The Settings window's page tabs sit in a tab list without positions.
    // TODO(settings_window.rs, another lane's): `.position_in_set(i + 1, pages.len())` on each `settings-tab-*`.
    ("*", "settings-tab-*", Check::NoPosition),
    // The new-device sheet's step list items carry no position.
    // TODO(new_device.rs, another lane's): `.position_in_set(i + 1, steps.len())` on each `new-device-step-*`.
    ("*", "new-device-step-*", Check::NoPosition),
];

/// One finding.
#[derive(Debug)]
struct Finding {
    check: Check,
    key: String,
    role: Role,
    label: String,
}

fn interactive(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::Link
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::ComboBox
            | Role::Slider
            | Role::ListBoxOption
            | Role::TreeItem
    )
}

fn has_alnum(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

/// The name a screen reader reads for `id`: its label, its value (a field), or the text under it.
fn name_of(nodes: &HashMap<NodeId, &Node>, id: NodeId, depth: usize) -> String {
    let Some(n) = nodes.get(&id) else { return String::new() };
    let own = n.label().or_else(|| n.value()).unwrap_or_default();
    if has_alnum(own) || depth == 0 {
        return own.to_string();
    }
    n.children().iter().map(|c| name_of(nodes, *c, depth.saturating_sub(1))).find(|s| has_alnum(s)).unwrap_or_default()
}

fn toggle_like(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("toggle") || k.ends_with("-switch") || k.ends_with("-checkbox")
}

/// Every finding in `tree`.
fn audit(tree: &TreeUpdate) -> Vec<Finding> {
    let nodes: HashMap<NodeId, &Node> = tree.nodes.iter().map(|(id, n)| (*id, n)).collect();
    let mut out = Vec::new();
    for (id, n) in &tree.nodes {
        if n.is_hidden() || n.is_disabled() && n.label().is_none() && !interactive(n.role()) {
            continue;
        }
        let key = n.author_id().unwrap_or_default().to_string();
        let role = n.role();
        let label = n.label().unwrap_or_default().to_string();
        let mut found = |check| out.push(Finding { check, key: key.clone(), role, label: label.clone() });
        if interactive(role) && !has_alnum(&name_of(&nodes, *id, 3)) {
            found(Check::Unnamed);
        }
        if role == Role::Button && toggle_like(&key) && n.toggled().is_none() && n.is_expanded().is_none() {
            found(Check::ToggleAsButton);
        }
        if matches!(role, Role::ListItem | Role::ListBoxOption | Role::Tab | Role::TreeItem) && n.position_in_set().is_none() {
            found(Check::NoPosition);
        }
    }
    out
}

fn key_matches(pattern: &str, key: &str) -> bool {
    pattern.strip_suffix('*').map_or(pattern == key, |p| key.starts_with(p))
}

fn allowed(scene: &str, f: &Finding) -> bool {
    ALLOWED.iter().any(|(s, k, c)| (*s == "*" || *s == scene) && key_matches(k, &f.key) && *c == f.check)
}

/// The findings of one scene, minus the allowed ones.
fn unallowed(scene: &str, tree: &TreeUpdate) -> Vec<String> {
    audit(tree)
        .into_iter()
        .filter(|f| !allowed(scene, f))
        .map(|f| format!("{scene}: {:?} {:?} key={:?} label={:?}", f.check, f.role, f.key, f.label))
        .collect()
}

fn main_window(scene: fn(&mut State)) -> Runtime<State> {
    let mut s = crate::init();
    scene(&mut s);
    let mut rt = Runtime::new(s, view::view, (1340.0, 900.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

fn pop_out(scene: fn(&mut popout::Window)) -> Runtime<popout::Window> {
    let mut w = popout::Window::default();
    scene(&mut w);
    let mut rt = Runtime::new(w, popout::view, (1100.0, 760.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

/// Every main-window scene and pop-out scene under `host`'s spelling.
fn walk(host: Host) -> Vec<String> {
    let _host = crate::shortcut_label::as_host(host);
    let mut found = Vec::new();
    for (_, set) in scene_sets() {
        for (name, scene) in set {
            found.extend(unallowed(name, &main_window(*scene).accessibility_tree()));
        }
    }
    for (name, scene) in popout::SCENES.iter() {
        found.extend(unallowed(name, &pop_out(*scene).accessibility_tree()));
    }
    found
}

#[test]
fn every_scene_names_its_controls_and_exposes_toggles_and_positions() {
    let found = walk(Host::Macos);
    assert!(found.is_empty(), "{} accessibility findings:\n{}", found.len(), found.join("\n"));
}

#[test]
fn the_same_holds_under_the_windows_host() {
    let found = walk(Host::Windows);
    assert!(found.is_empty(), "{} accessibility findings:\n{}", found.len(), found.join("\n"));
}

#[test]
fn the_audit_catches_what_it_names() {
    use rune::accesskit::{Toggled, TreeId, TreeInfo};
    let mut root = Node::new(Role::Window);
    let mut bare = Node::new(Role::Button);
    bare.set_author_id("save");
    let mut toggle = Node::new(Role::Button);
    toggle.set_author_id("sidebar-toggle");
    toggle.set_label("Hide Device List");
    let mut on = Node::new(Role::Button);
    on.set_author_id("panel-toggle");
    on.set_label("Panel");
    on.set_toggled(Toggled::True);
    let mut item = Node::new(Role::ListItem);
    item.set_label("iPhone");
    root.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    let tree = TreeUpdate {
        nodes: vec![(NodeId(1), root), (NodeId(2), bare), (NodeId(3), toggle), (NodeId(4), on), (NodeId(5), item)],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
    };
    let checks: Vec<(Check, String)> = audit(&tree).into_iter().map(|f| (f.check, f.key)).collect();
    assert_eq!(
        checks,
        [(Check::Unnamed, "save".into()), (Check::ToggleAsButton, "sidebar-toggle".into()), (Check::NoPosition, String::new())]
    );
}
