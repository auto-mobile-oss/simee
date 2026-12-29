//! #2026: the accessibility tree of every headless scene, checked for what Accessibility Insights'
//! automated checks and a screen reader trip over on Windows (UI Automation) and elsewhere:
//! an interactive element with no name, an icon-only button with no label, a toggle exposed as a
//! plain button, and a list item with no position. Rune builds the same tree `--tree` prints and
//! its UI Automation bridge serves, so a regression shows here without Narrator.
//!
//! A scene also fails when its tree is nearly empty or has nothing interactive (the audit would
//! pass vacuously), and an [`ALLOWED`] entry that never fires fails as stale.
//!
//! Limit: Rune's tree gives a button no role or state that says "this is a toggle", so a toggle
//! built as a plain button is found only by its key (`toggle`, `-switch`, `-checkbox`). One built
//! as `role("switch")`/`checked` is exposed properly and passes.
//!
//! Names are read as UI Automation reads them (`rune_a11y`'s `NodeRef::labelled_by`, which keeps
//! AccessKit's rules): a node's own label, a `Label`'s value, and only for
//! the roles it names from their content (buttons, check boxes, links, menu items, radio
//! buttons) the labels of the `Label` and `Image` children under them. Rune sets the label of
//! the other content-named roles (tabs, options, list items, switches, status) itself. A field's
//! value or a container's text is not its UIA name.
//!
//! Past names, what UIA needs that VoiceOver forgives:
//! - a switch, check box or radio button carries its state (`Toggled`), or UIA has no Toggle
//!   pattern and Narrator reads no "on"/"off";
//! - an image (the device's screen, a chart) has a name, or Accessibility Insights flags it;
//! - a status or alert is a live region with a name: the UI Automation bridge raises
//!   `UIA_LiveRegionChangedEventId` only for a named node whose `Live` isn't `Off`.
//!
//! What the walk can't tell stays in [`ALLOWED`], each with its reason and the file to fix.

use rune::rune_a11y::{Live, Node, NodeId, Role, TreeUpdate};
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
    /// A switch, check box, radio button or checkable menu item with no toggled state: no UIA
    /// Toggle pattern (or SelectionItem, for a radio button).
    NoState,
    /// An image with no name: the device's screen, a chart, a thumbnail.
    UnnamedImage,
    /// A status, alert or log that UIA won't announce: no name, or its live setting `Off`.
    SilentLive,
    /// One of the [`LIVE_KEYS`] (a device booting, the window's work) that isn't a live region,
    /// so Narrator and NVDA don't say when it changes.
    NotLive,
}

/// Elements whose words change while the user waits and must be announced: the selected
/// device's job ("Booting…") and the window's work ("1 device booting").
const LIVE_KEYS: &[&str] = &["busy", "window-busy"];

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
    // The device's screen is a keyed, focusable picture: an Image to UIA, with no name.
    // TODO(view.rs `screen`, another lane's): `.label(format!("{name} screen, {state}"))` on
    // `device-screen`, and `.role("none")` on `live_surface`'s inner `device-pixels` (the outer
    // element carries the name; frames change pixels, not the tree, so UIA isn't flooded).
    ("*", "device-screen", Check::UnnamedImage),
    ("*", "device-pixels", Check::UnnamedImage),
    // TODO(popout.rs `screen`, another lane's): the same label on `popout-screen`.
    ("*", "popout-screen", Check::UnnamedImage),
    // TODO(split_view.rs / popout.rs, another lane's): `.label("<device name> screen")` on each
    // split pane's `pane-screen-*` and `pane-companion-*` (a foldable's second screen).
    ("*", "pane-screen-*", Check::UnnamedImage),
    ("*", "pane-companion-*", Check::UnnamedImage),
    // "Booting…" is plain text: Narrator says nothing when it changes.
    // TODO(view.rs `stage`, another lane's): `.live_region(LiveRegion::Polite)` on `busy`, and on
    // the sidebar's `window-busy` ("1 device booting"), which no scene shows yet: the first scene
    // that does fails here until it is live.
    ("*", "busy", Check::NotLive),
];

/// Rune's own announcer: the window's last child, a keyless `Status` that is `Polite` and has a
/// name only while `Tx::announce` has words. Silent by design between announcements.
fn is_announcer(n: &Node) -> bool {
    n.role() == Role::Status && n.author_id().is_none() && n.children().is_empty() && n.live().is_some()
}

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

/// The roles `rune_a11y` names from the `Label` and `Image` nodes under them when they
/// have no label of their own (`NodeRef::labelled_by`).
fn named_from_descendants(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::DefaultButton
            | Role::Link
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::RadioButton
    )
}

/// A node's own words as a labeling descendant gives them: a `Label`'s value, else its label.
fn direct_words(n: &Node) -> &str {
    if n.role() == Role::Label { n.value() } else { n.label() }.unwrap_or_default()
}

/// The words under `id` that name a content-named parent: `Label` and `Image` children, looking
/// through `GenericContainer`s and skipping every other subtree (`descendant_label_filter`).
fn descendant_words(nodes: &HashMap<NodeId, &Node>, id: NodeId, out: &mut Vec<String>) {
    let Some(n) = nodes.get(&id) else { return };
    for c in n.children() {
        let Some(child) = nodes.get(c) else { continue };
        match child.role() {
            Role::Label | Role::Image => out.push(direct_words(child).to_string()),
            Role::GenericContainer => descendant_words(nodes, *c, out),
            _ => {}
        }
    }
}

/// The name UI Automation reads for `id`: its label, a `Label`'s
/// value, the labels that label it, or for [`named_from_descendants`] roles the words under
/// it. A field's value is what the user typed, not its name, and a container's text isn't either.
fn name_of(nodes: &HashMap<NodeId, &Node>, id: NodeId) -> String {
    let Some(n) = nodes.get(&id) else { return String::new() };
    if n.role() == Role::Label {
        return n.value().unwrap_or_default().to_string();
    }
    if let Some(l) = n.label() {
        return l.to_string();
    }
    let mut words = Vec::new();
    if n.labelled_by().is_empty() && named_from_descendants(n.role()) {
        descendant_words(nodes, id, &mut words);
    } else {
        words.extend(n.labelled_by().iter().filter_map(|l| nodes.get(l)).map(|l| direct_words(l).to_string()));
    }
    words.retain(|w| !w.is_empty());
    words.join(" ")
}

/// Roles whose state UIA reads from `Toggled`: the Toggle pattern, or SelectionItem for radios.
fn stateful(role: Role) -> bool {
    matches!(role, Role::Switch | Role::CheckBox | Role::RadioButton | Role::MenuItemCheckBox | Role::MenuItemRadio)
}

/// Roles that are live regions by nature: their changes are meant to be announced.
fn live_role(role: Role) -> bool {
    matches!(role, Role::Status | Role::Alert | Role::Log)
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
        let named = has_alnum(&name_of(&nodes, *id));
        if interactive(role) && !named {
            found(Check::Unnamed);
        }
        if stateful(role) && n.toggled().is_none() {
            found(Check::NoState);
        }
        if matches!(role, Role::Image | Role::Canvas) && !named {
            found(Check::UnnamedImage);
        }
        // A node that is live by role or by setting must be heard: named, and not `Off`.
        let live = n.live();
        let heard = named && live.is_some_and(|l| l != Live::Off);
        if (live_role(role) || live.is_some_and(|l| l != Live::Off)) && !heard && !is_announcer(n) {
            found(Check::SilentLive);
        }
        if LIVE_KEYS.contains(&key.as_str()) && live.is_none_or(|l| l == Live::Off) {
            found(Check::NotLive);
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

/// One scene of the walk: a main-window scene or a pop-out scene.
#[derive(Clone, Copy)]
enum Job {
    Main(&'static str, fn(&mut State)),
    Pop(&'static str, fn(&mut popout::Window)),
}

/// Every main-window scene and every pop-out scene.
fn jobs() -> Vec<Job> {
    let mains = scene_sets().into_iter().flat_map(|(_, set)| set.iter().map(|(n, f)| Job::Main(n, *f)));
    mains.chain(popout::SCENES.iter().map(|(n, f)| Job::Pop(n, *f))).collect()
}

/// Both hosts' walks. Each scene builds and audits independently and the host is a thread-local
/// spelling, so the scenes of both hosts are shared out over the machine's cores; the reports
/// merge in scene order, so findings read as one sequential walk's would.
fn walk_both() -> (Report, Report) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let jobs = jobs();
    let hosts = [Host::Macos, Host::Windows];
    let total = jobs.len() * hosts.len();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(total);
    let mut done: Vec<(usize, Report)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= total {
                            return out;
                        }
                        let _host = crate::shortcut_label::as_host(hosts[i / jobs.len()]);
                        let mut report = Report::default();
                        match jobs[i % jobs.len()] {
                            Job::Main(name, scene) => check_scene(name, &main_window(scene).accessibility_tree(), &mut report),
                            Job::Pop(name, scene) => check_scene(name, &pop_out(scene).accessibility_tree(), &mut report),
                        }
                        out.push((i, report));
                    }
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    done.sort_by_key(|(i, _)| *i);
    let mut reports = (Report::default(), Report::default());
    for (i, r) in done {
        let into = if i / jobs.len() == 0 { &mut reports.0 } else { &mut reports.1 };
        into.found.extend(r.found);
        into.used.extend(r.used);
    }
    reports
}

/// Both hosts' walks, run once for the three tests below.
fn both() -> &'static (Report, Report) {
    static BOTH: std::sync::OnceLock<(Report, Report)> = std::sync::OnceLock::new();
    BOTH.get_or_init(walk_both)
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
    use rune::rune_a11y::{Toggled, TreeId, TreeInfo, UpdateKind};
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
    // Named by the text under it (a `Label`'s value, as AccessKit reads it): passes. Its
    // sibling's child text has no letters: fails.
    let mut by_child = Node::new(Role::Button);
    by_child.set_author_id("by-child");
    by_child.set_children(vec![NodeId(7)]);
    let mut child_text = Node::new(Role::Label);
    child_text.set_value("Open");
    let mut icon_only = Node::new(Role::Button);
    icon_only.set_author_id("icon-only");
    icon_only.set_children(vec![NodeId(9)]);
    let mut glyph = Node::new(Role::Label);
    glyph.set_value("\u{2022}");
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
    // A switch with no state fails; a check box with one passes.
    let mut switch = Node::new(Role::Switch);
    switch.set_author_id("a-switch");
    switch.set_label("Wi-Fi");
    let mut check = Node::new(Role::CheckBox);
    check.set_author_id("a-check");
    check.set_label("Keep");
    check.set_toggled(Toggled::False);
    // An image with no name fails.
    let mut screen = Node::new(Role::Image);
    screen.set_author_id("a-screen");
    // A status that isn't live fails; one that is passes, and so does Rune's silent announcer.
    let mut status = Node::new(Role::Status);
    status.set_author_id("a-status");
    status.set_label("API on");
    let mut busy = Node::new(Role::Label);
    busy.set_author_id("busy");
    busy.set_value("Booting\u{2026}");
    let mut announcer = Node::new(Role::Status);
    announcer.set_live(Live::Polite);
    // UIA doesn't name a button from text inside a group under it.
    let mut in_group = Node::new(Role::Button);
    in_group.set_author_id("in-group");
    in_group.set_children(vec![NodeId(20)]);
    let mut group = Node::new(Role::Group);
    group.set_children(vec![NodeId(21)]);
    let mut hidden_text = Node::new(Role::Label);
    hidden_text.set_value("Hidden");
    let mut live_ok = Node::new(Role::Status);
    live_ok.set_author_id("live-ok");
    live_ok.set_label("Saved");
    live_ok.set_live(Live::Polite);
    root.set_children((2..=22).map(NodeId).collect::<Vec<_>>());
    let nodes: Vec<(NodeId, Node)> = [
        bare,
        toggle,
        on,
        item,
        by_child,
        child_text,
        icon_only,
        glyph,
        field,
        tab,
        option,
        switch,
        check,
        screen,
        status,
        busy,
        announcer,
        in_group,
        group,
        hidden_text,
        live_ok,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, n)| (NodeId(i as u64 + 2), n))
    .collect();
    let tree = TreeUpdate {
        nodes: std::iter::once((NodeId(1), root)).chain(nodes).collect(),
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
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
            (Check::NoState, "a-switch".into()),
            (Check::UnnamedImage, "a-screen".into()),
            (Check::SilentLive, "a-status".into()),
            (Check::NotLive, "busy".into()),
            (Check::Unnamed, "in-group".into()),
        ]
    );
}
