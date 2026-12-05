//! #2026: the accessibility tree of every headless scene, checked for what Accessibility Insights'
//! automated checks and a screen reader trip over on Windows (UI Automation) and elsewhere:
//! an interactive element with no name, an icon-only button with no label, a toggle exposed as a
//! plain button, and a list item with no position. Rune builds the same tree `--tree` prints and
//! `accesskit_windows` serves, so a regression shows here without Narrator.
//!
//! A scene also fails when its tree is nearly empty or has nothing interactive (the audit would
//! pass vacuously), and an [`ALLOWED`] entry that never fires fails as stale.
//!
//! Limit: Rune's tree gives a button no role or state that says "this is a toggle", so a toggle
//! built as a plain button is found only by its key (`toggle`, `-switch`, `-checkbox`). One built
//! as `role("switch")`/`checked` is exposed properly and passes.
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

fn is_field(role: Role) -> bool {
    matches!(role, Role::TextInput | Role::MultilineTextInput | Role::SearchInput | Role::ComboBox)
}

/// The name a screen reader reads for `id`: its label, or the text under it. A field's value is
/// what the user typed, not its name, so an unlabeled field with text in it is still unnamed.
fn name_of(nodes: &HashMap<NodeId, &Node>, id: NodeId, depth: usize) -> String {
    let Some(n) = nodes.get(&id) else { return String::new() };
    let own = if is_field(n.role()) { n.label() } else { n.label().or_else(|| n.value()) }.unwrap_or_default();
    if has_alnum(own) || depth == 0 {
        return own.to_string();
    }
    n.children().iter().map(|c| name_of(nodes, *c, depth.saturating_sub(1))).find(|s| has_alnum(s)).unwrap_or_default()
}

fn toggle_like(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("toggle") || k.ends_with("-switch") || k.ends_with("-checkbox")
}

/// How many nodes in `tree` are interactive and visible.
fn interactive_count(tree: &TreeUpdate) -> usize {
    tree.nodes.iter().filter(|(_, n)| !n.is_hidden() && interactive(n.role())).count()
}

/// Scenes whose tree is allowed to have no interactive element: none yet.
const NO_INTERACTIVE: &[&str] = &[];

/// The least nodes a scene's tree has: a window, its panes and a few controls.
const MIN_NODES: usize = 8;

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

/// The index in [`ALLOWED`] of the entry that covers `f`.
fn allowed(scene: &str, f: &Finding) -> Option<usize> {
    ALLOWED.iter().position(|(s, k, c)| (*s == "*" || *s == scene) && key_matches(k, &f.key) && *c == f.check)
}

/// What one walk found: the unallowed findings and the [`ALLOWED`] entries that fired.
#[derive(Default)]
struct Report {
    found: Vec<String>,
    used: std::collections::HashSet<usize>,
}

/// The findings of one scene, minus the allowed ones, and the scene's own sanity checks.
fn check_scene(scene: &str, tree: &TreeUpdate, report: &mut Report) {
    if tree.nodes.len() < MIN_NODES {
        report.found.push(format!("{scene}: only {} nodes in the tree", tree.nodes.len()));
    }
    if interactive_count(tree) == 0 && !NO_INTERACTIVE.contains(&scene) {
        report.found.push(format!("{scene}: no interactive element in the tree"));
    }
    for f in audit(tree) {
        match allowed(scene, &f) {
            Some(i) => {
                report.used.insert(i);
            }
            None => report.found.push(format!("{scene}: {:?} {:?} key={:?} label={:?}", f.check, f.role, f.key, f.label)),
        }
    }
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
fn walk(host: Host) -> Report {
    let _host = crate::shortcut_label::as_host(host);
    let mut report = Report::default();
    for (_, set) in scene_sets() {
        for (name, scene) in set {
            check_scene(name, &main_window(*scene).accessibility_tree(), &mut report);
        }
    }
    for (name, scene) in popout::SCENES.iter() {
        check_scene(name, &pop_out(*scene).accessibility_tree(), &mut report);
    }
    report
}

/// Both hosts' walks, run once for the three tests below.
fn both() -> &'static (Report, Report) {
    static BOTH: std::sync::OnceLock<(Report, Report)> = std::sync::OnceLock::new();
    BOTH.get_or_init(|| (walk(Host::Macos), walk(Host::Windows)))
}

#[test]
fn every_scene_names_its_controls_and_exposes_toggles_and_positions() {
    let found = &both().0.found;
    assert!(found.is_empty(), "{} accessibility findings:\n{}", found.len(), found.join("\n"));
}

#[test]
fn the_same_holds_under_the_windows_host() {
    let found = &both().1.found;
    assert!(found.is_empty(), "{} accessibility findings:\n{}", found.len(), found.join("\n"));
}

#[test]
fn no_allowed_entry_is_stale() {
    let (mac, win) = both();
    let stale: Vec<String> = ALLOWED
        .iter()
        .enumerate()
        .filter(|(i, _)| !mac.used.contains(i) && !win.used.contains(i))
        .map(|(_, (s, k, c))| format!("{s} {k} {c:?}"))
        .collect();
    assert!(stale.is_empty(), "ALLOWED entries that never fired (fixed? remove them):\n{}", stale.join("\n"));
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
    // Named by the text under it: passes. Its sibling's child text has no letters: fails.
    let mut by_child = Node::new(Role::Button);
    by_child.set_author_id("by-child");
    by_child.set_children(vec![NodeId(7)]);
    let mut child_text = Node::new(Role::Label);
    child_text.set_label("Open");
    let mut icon_only = Node::new(Role::Button);
    icon_only.set_author_id("icon-only");
    icon_only.set_children(vec![NodeId(9)]);
    let mut glyph = Node::new(Role::Label);
    glyph.set_label("\u{2022}");
    // A field's value is not its name.
    let mut field = Node::new(Role::TextInput);
    field.set_author_id("field");
    field.set_value("typed text");
    let mut tab = Node::new(Role::Tab);
    tab.set_author_id("a-tab");
    tab.set_label("General");
    let mut option = Node::new(Role::ListBoxOption);
    option.set_author_id("an-option");
    option.set_label("Large");
    root.set_children((2..=12).map(NodeId).collect::<Vec<_>>());
    let nodes: Vec<(NodeId, Node)> = [bare, toggle, on, item, by_child, child_text, icon_only, glyph, field, tab, option]
        .into_iter()
        .enumerate()
        .map(|(i, n)| (NodeId(i as u64 + 2), n))
        .collect();
    let tree = TreeUpdate {
        nodes: std::iter::once((NodeId(1), root)).chain(nodes).collect(),
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
    };
    let checks: Vec<(Check, String)> = audit(&tree).into_iter().map(|f| (f.check, f.key)).collect();
    assert_eq!(
        checks,
        [
            (Check::Unnamed, "save".into()),
            (Check::ToggleAsButton, "sidebar-toggle".into()),
            (Check::NoPosition, String::new()),
            (Check::Unnamed, "icon-only".into()),
            (Check::Unnamed, "field".into()),
            (Check::NoPosition, "a-tab".into()),
            (Check::NoPosition, "an-option".into()),
        ]
    );
}
