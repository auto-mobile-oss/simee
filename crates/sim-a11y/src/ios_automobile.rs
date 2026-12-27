//! AutoMobile's iOS hierarchy on `observe` and `watch` (`view: automobile`, #5457), from the frame the
//! helper's read already gave ([`super::ios_wire`]): no other read of the device.
//!
//! AutoMobile's iOS tree is made in two steps, and [`view`] is both, over a frame's windows (paths are
//! AutoMobile's, at `c6edacc84`):
//!
//! 1. Its XCUITest runner names each element (`ElementLocator+Optimization.swift`: class, role,
//!    clickable) and writes its fields (`ElementLocator+Snapshot.swift`), leaving out what is off screen
//!    or empty. The element type is the frame's `native.automation_type`.
//! 2. Its converter puts the fields under `$` and prunes (`IosHierarchyConverter.ts`): a `UIView`,
//!    `UIWindow` or `UIImageView` that says nothing gives way to its children, a label that repeats its
//!    control's text, a repeated scroll bar and an icon's artwork go. Then each node without an
//!    identifier gets a `view-id` from its content (`StableNodeIdentity.ts`), byte for byte AutoMobile's
//!    when the tree under it is.
//!
//! The answer is a v1 frame: each kept node is the reader's, key and all, with `$` (the attributes) and
//! `extras` beside its own fields, so `act` and a diff name it as before. `$` and `extras` with
//! `children` as `node` is AutoMobile's node.
//!
//! Pure; the field mapping and what is left out are in docs/automobile-observe.md.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::ios_ax::is_shell;
use super::ios_dupes::DUPLICATE_OF;
use super::ios_identity::{self, SHEET};
use super::observe_view::{AUTOMOBILE, BARE_ROOT, holds, json_of, renumber, written};
use super::wire::{Node, ObserveFrame, PrimaryWindow, Window};
use super::{Bounds, Role};

/// The extra that says how far from the front a node's window is, 0 the topmost
/// (`iosWindowLayer.ts`): on a window's top nodes when two or more windows have any.
pub const WINDOW_LAYER: &str = "automobile:iosWindowLayer";

/// How far off the screen an element is still read, in points (`shouldIncludeSnapshotChild`).
const OFF_SCREEN_MARGIN: f64 = 50.0;

type Attrs = Map<String, Value>;

/// A node on its way through the converter: the reader's, without its children, and AutoMobile's.
#[derive(Clone, Debug)]
struct Am {
    node: Node,
    attrs: Attrs,
    extras: Attrs,
    children: Vec<Am>,
}

// ---- What the runner says of an element ---------------------------------------------------------

/// The runner's name, role and traits of an element type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kind {
    class: &'static str,
    role: Option<&'static str>,
    clickable: bool,
    scrollable: bool,
    checkable: bool,
    text_input: bool,
}

/// `mapElementType`, `mapRole`, `isActuallyClickableType`, `isScrollableType` and `isCheckableType` of
/// an `XCUIElementType` number (a frame's numbering: 1 is the application, 2 a window).
fn kind_of_type(automation_type: i64) -> Kind {
    let view = Kind { class: "UIView", ..Kind::default() };
    let named = |class| Kind { class, ..Kind::default() };
    let control = |class, role| Kind { class, role, clickable: true, ..Kind::default() };
    let input = |class| Kind { text_input: true, ..control(class, Some("textfield")) };
    let list = |class| Kind { class, role: Some("list"), scrollable: true, ..Kind::default() };
    match automation_type {
        1 => named("XCUIApplication"),
        2 => named("UIWindow"),
        5 => control(SHEET, None),
        7 => control("UIAlertController", None),
        9 => control("UIButton", Some("button")),
        10 => Kind { checkable: true, ..control("UIView", Some("radio")) },
        12 => Kind { checkable: true, ..control("UIView", Some("checkbox")) },
        19 => named("UIKeyboard"),
        20 => control("UIKeyboardKey", None),
        21 => named("UINavigationBar"),
        22 => control("UITabBar", None),
        24 => named("UIToolbar"),
        26 => list("UITableView"),
        32 => list("UICollectionView"),
        33 => control("UISlider", Some("slider")),
        35 => Kind { role: Some("progressbar"), ..named("UIProgressView") },
        36 => named("UIActivityIndicatorView"),
        37 => control("UISegmentedControl", None),
        38 => control("UIPickerView", None),
        40 => Kind { checkable: true, ..control("UISwitch", Some("switch")) },
        42 => control("UILink", Some("link")),
        43 => control("UIImageView", Some("image")),
        44 => control("SBIconView", Some("button")),
        45 => input("UISearchBar"),
        46 => Kind { scrollable: true, ..named("UIScrollView") },
        48 => Kind { role: Some("text"), ..named("UILabel") },
        49 => input("UITextField"),
        50 => input("UISecureTextField"),
        51 => control("UIDatePicker", None),
        52 => Kind { scrollable: true, ..input("UITextView") },
        58 => Kind { scrollable: true, ..named("WKWebView") },
        75 => control("UITableViewCell", Some("listitem")),
        79 => control("UIStepper", None),
        80 => control("UIView", Some("tab")),
        _ => view,
    }
}

fn native_str<'a>(n: &'a Node, name: &str) -> Option<&'a str> {
    n.native.get(name).and_then(Value::as_str)
}

fn automation_type(n: &Node) -> Option<i64> {
    n.native.get("automation_type").and_then(Value::as_i64)
}

/// What the runner calls `n` when it is an alert or a sheet.
fn modal_class(n: &Node) -> Option<&'static str> {
    ios_identity::modal_class_of(automation_type(n), native_str(n, "class"), native_str(n, "base_class"))
}

fn is_secure(n: &Node) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == "password"))
}

fn kind(n: &Node) -> Kind {
    if let Some(modal) = modal_class(n) {
        return kind_of_type(if modal == SHEET { 5 } else { 7 });
    }
    if is_secure(n) {
        return kind_of_type(50);
    }
    match automation_type(n) {
        // A web page's fields have no element type of their own; their text entry trait says it.
        Some(0) | None if n.role == Role::TextField => kind_of_type(49),
        Some(t) => kind_of_type(t),
        // A node with no element type at all: simee's role stands in.
        None => kind_of_type(match n.role {
            Role::Button => 9,
            Role::Text | Role::Heading => 48,
            Role::Image => 43,
            Role::Link => 42,
            Role::Switch => 40,
            Role::Checkbox => 12,
            Role::Radio => 10,
            Role::Slider => 33,
            Role::ListItem => 75,
            Role::List => 32,
            Role::ScrollView => 46,
            Role::Web => 58,
            Role::Tab => 80,
            _ => 0,
        }),
    }
}

/// `n`'s fields as the runner writes them and the converter names them: only what is known, and a
/// boolean only when true.
fn attributes(n: &Node, scale: f64) -> Attrs {
    let kind = kind(n);
    let mut out = Attrs::new();
    let mut put = |name: &str, value: Value| {
        out.insert(name.to_owned(), value);
    };
    let enabled = n.enabled != Some(false);
    if let Some(label) = n.label.as_deref().filter(|t| !t.is_empty()) {
        put("text", json!(label));
        if kind.role == Some("link") {
            put("semantic-links", json!([{"text": label, "occurrence": 0}]));
        }
    }
    // An empty field says `""`, one that couldn't be read says nothing.
    if let Some(value) = n.value.as_deref().filter(|_| kind.text_input) {
        put("value", json!(value));
    }
    if let Some(id) = n.identifier.as_deref().filter(|t| !t.is_empty()) {
        put("resource-id", json!(id));
        put("view-id", json!(id));
    }
    put("class", json!(kind.class));
    if let Some(b) = n.bounds.filter(|b| has_area(*b)) {
        // The runner cuts each edge to a whole point.
        let point = |px: i32| (f64::from(px) / scale).trunc() as i64;
        put("bounds", json!({"left": point(b.x), "top": point(b.y), "right": point(b.x + b.width), "bottom": point(b.y + b.height)}));
    }
    if n.heading == Some(true) {
        put("role", json!("heading"));
    } else if let Some(role) = kind.role {
        put("role", json!(role));
    }
    if let Some(hint) = n.hint.as_deref().filter(|t| !t.is_empty()) {
        put("hint-text", json!(hint));
    }
    for (name, on) in [
        ("clickable", kind.clickable && enabled),
        ("focused", n.focused == Some(true)),
        ("scrollable", kind.scrollable),
        ("password", is_secure(n)),
        ("checkable", kind.checkable),
        ("checked", kind.checkable && n.checked == Some(true)),
        ("selected", n.selected == Some(true)),
    ] {
        if on {
            put(name, json!("true"));
        }
    }
    if kind.text_input && enabled {
        put("actions", json!(["set_text", "clear_text"]));
    }
    out
}

fn has_area(b: Bounds) -> bool {
    b.width > 0 && b.height > 0
}

fn any_area(n: &Node) -> bool {
    n.children.iter().any(|c| c.bounds.is_some_and(has_area) || any_area(c))
}

/// The screen a window is read for: its size in pixels and its pixels per point.
#[derive(Clone, Copy, Debug)]
struct Screen {
    width: f64,
    height: f64,
    scale: f64,
}

/// Whether the runner reads `child` (`shouldIncludeSnapshotChild`): on the screen, or near it, or an
/// empty box around something that has one. The copy of an element the read lists twice
/// ([`super::ios_dupes`]) isn't, as the runner drops it.
fn included(child: &Node, screen: Screen) -> bool {
    if child.native.contains_key(DUPLICATE_OF) {
        return false;
    }
    let Some(b) = child.bounds.filter(|b| has_area(*b)) else { return any_area(child) };
    let margin = OFF_SCREEN_MARGIN * screen.scale;
    let (x, y) = (f64::from(b.x), f64::from(b.y));
    x < screen.width + margin && y < screen.height + margin && x + f64::from(b.width) > -margin && y + f64::from(b.height) > -margin
}

fn build(n: &Node, screen: Screen) -> Am {
    Am {
        attrs: attributes(n, screen.scale),
        extras: Attrs::new(),
        children: n.children.iter().filter(|c| included(c, screen)).map(|c| build(c, screen)).collect(),
        node: Node { children: Vec::new(), ..n.clone() },
    }
}

// ---- The converter's pruning --------------------------------------------------------------------

fn is_true(a: &Attrs, name: &str) -> bool {
    a.get(name).is_some_and(|v| v == "true")
}

fn text<'a>(a: &'a Attrs, name: &str) -> &'a str {
    a.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn has_actions(a: &Attrs) -> bool {
    a.get("actions").and_then(Value::as_array).is_some_and(|l| !l.is_empty())
}

fn has_state(a: &Attrs) -> bool {
    ["scrollable", "focused", "accessibility-focused", "selected", "checked"].iter().any(|f| is_true(a, f))
}

/// `hasContentProperties`.
fn has_content(a: &Attrs) -> bool {
    ["text", "value", "resource-id", "content-desc", "test-tag", "role", "view-id"].iter().any(|f| !text(a, f).is_empty())
}

/// `hasStandaloneContentProperties`.
fn has_own_content(a: &Attrs) -> bool {
    ["value", "resource-id", "content-desc", "test-tag", "view-id"].iter().any(|f| !text(a, f).is_empty())
}

/// `isIconArtworkImage`.
fn is_icon_artwork(n: &Am) -> bool {
    let a = &n.attrs;
    text(a, "class") == "UIImageView"
        && n.children.is_empty()
        && n.extras.is_empty()
        && !["text", "hint-text", "semantic-links", "state-description", "error-message", "actions"].iter().any(|f| a.contains_key(*f))
        && !has_own_content(a)
        && !has_state(a)
        && !is_true(a, "long-clickable")
        && !is_true(a, "checkable")
}

/// `isRedundantStaticTextChild`: a label that only repeats the text of the control it is in.
fn repeats(parent_text: &str, child: &Am) -> bool {
    let a = &child.attrs;
    child.children.is_empty()
        && child.extras.is_empty()
        && text(a, "class") == "UILabel"
        && matches!(text(a, "role"), "" | "text")
        && text(a, "text").trim() == parent_text
        && !has_actions(a)
        && !has_state(a)
        && !["clickable", "focusable", "long-clickable", "checkable"].iter().any(|f| is_true(a, f))
        && !has_own_content(a)
}

fn is_scroll_bar(a: &Attrs) -> bool {
    text(a, "text").to_lowercase().contains("scroll bar")
}

/// `noiseSiblingKey`: what makes two of UIKit's scroll bars or dictation keys the same one.
fn noise_key(n: &Am) -> Option<String> {
    let a = &n.attrs;
    if !n.children.is_empty() || !n.extras.is_empty() || has_actions(a) || has_state(a) {
        return None;
    }
    let said = text(a, "text").trim().to_lowercase();
    if !is_scroll_bar(a) && said != "dictate" && said != "dictation" {
        return None;
    }
    Some(json!([text(a, "class"), text(a, "text"), text(a, "resource-id"), a.get("bounds")]).to_string())
}

/// `dropRedundantStaticTextChildren`, then `dedupeNoiseSiblings`.
fn compact(parent: &Attrs, children: Vec<Am>) -> Vec<Am> {
    let parent_text = text(parent, "text").trim();
    let owns = !parent_text.is_empty() && (is_true(parent, "clickable") || matches!(text(parent, "role"), "button" | "link" | "listitem"));
    let mut seen = HashSet::new();
    children.into_iter().filter(|c| !(owns && repeats(parent_text, c))).filter(|c| noise_key(c).is_none_or(|k| seen.insert(k))).collect()
}

/// `filterHierarchyNode` of a node below the root: the node with what is left under it, what is left
/// under it in its place, or nothing.
fn filter(n: Am, in_icon: bool) -> Vec<Am> {
    if in_icon && is_icon_artwork(&n) {
        return Vec::new();
    }
    let in_icon = in_icon || text(&n.attrs, "class") == "SBIconView";
    let below = n.children.into_iter().flat_map(|c| filter(c, in_icon)).collect();
    let children = compact(&n.attrs, below);
    let a = &n.attrs;
    let says_nothing = !has_content(a) && !has_state(a);
    if says_nothing && !children.is_empty() && matches!(text(a, "class"), "UIWindow" | "UIView" | "UIImageView") {
        // A wrapper of scroll bars only goes with them (the runner's `containsOnlyUnprotectedScrollBarNoise`).
        let only_bars = children.iter().all(|c| is_scroll_bar(&c.attrs) && !is_true(&c.attrs, "clickable") && !has_own_content(&c.attrs));
        return if only_bars { Vec::new() } else { children };
    }
    if says_nothing && !is_true(a, "clickable") && children.is_empty() {
        return Vec::new();
    }
    vec![Am { children, ..n }]
}

/// Takes the alerts and sheets out of `n`'s subtree, outermost, in document order: the runner reads
/// them apart and puts them after the rest (`getSystemAlerts`).
fn take_modals(n: &mut Node, out: &mut Vec<Node>) {
    for mut c in std::mem::take(&mut n.children) {
        if modal_class(&c).is_some() {
            out.push(c);
        } else {
            take_modals(&mut c, out);
            n.children.push(c);
        }
    }
}

// ---- The ids of nodes without one ---------------------------------------------------------------

/// The first `digits` hex digits of the SHA-256 of the JSON array `parts`, as `StableNodeIdentity.ts`
/// writes and hashes it.
fn hash(parts: &Value, digits: usize) -> String {
    let mut hex = String::with_capacity(digits);
    for byte in &Sha256::digest(parts.to_string().as_bytes())[..digits / 2] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// `text` with each run of digits as one `0`. AutoMobile's digits are decimal ones only; a number
/// that isn't (`½`) counts here too.
fn without_digits(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        match (c.is_numeric(), in_run) {
            (true, true) => {}
            (true, false) => out.push('0'),
            (false, _) => out.push(c),
        }
        in_run = c.is_numeric();
    }
    out
}

fn is_editable(a: &Attrs) -> bool {
    a.get("actions").and_then(Value::as_array).is_some_and(|l| l.iter().any(|v| v == "set_text"))
}

/// The text that says what a node is: a field's hint (or the label it holds), never what was typed.
fn identity_text(n: &Am) -> &str {
    if !is_editable(&n.attrs) {
        return text(&n.attrs, "text");
    }
    if n.attrs.contains_key("hint-text") {
        return text(&n.attrs, "hint-text");
    }
    let label = |c: &&Am| !is_editable(&c.attrs) && !is_true(&c.attrs, "clickable") && !text(&c.attrs, "text").is_empty();
    n.children.iter().find(label).map_or("", |c| text(&c.attrs, "text"))
}

/// Pre-order, each node's hash of its own content (with the shape under it) and of the text under it.
/// Answers what the node adds to its parent's two.
fn hashes(n: &Am, out: &mut Vec<(String, String)>) -> (String, String) {
    let at = out.len();
    out.push(Default::default());
    let (shapes, texts): (Vec<String>, Vec<String>) = n.children.iter().map(|c| hashes(c, out)).unzip();
    let (class, id) = (text(&n.attrs, "class"), text(&n.attrs, "resource-id"));
    // `resource-id`, `content-desc`, `text`, `test-tag`: iOS nodes have no `content-desc` or `test-tag`.
    out[at] = (hash(&json!([class, id, "", identity_text(n), "", shapes]), 16), hash(&json!([class, texts]), 8));
    (hash(&json!([class, id, "", "", shapes]), 16), hash(&json!([class, "", without_digits(identity_text(n)), texts]), 16))
}

/// `assignIosStableViewIds`: a `view-id` for every node without an identifier: `s2-<hash>` when its
/// content is the only such in the frame, else with the hash of the text under it when that tells it
/// apart (`~`), else with its place among its likes (`-1`, `-2`).
fn assign_view_ids(tops: &mut [&mut Am]) {
    let mut ids = Vec::new();
    for n in tops.iter() {
        hashes(n, &mut ids);
    }
    fn each(n: &mut Am, at: &mut usize, visit: &mut impl FnMut(usize, &mut Attrs)) {
        let mine = *at;
        *at += 1;
        if !n.attrs.contains_key("resource-id") {
            visit(mine, &mut n.attrs);
        }
        for c in &mut n.children {
            each(c, at, visit);
        }
    }
    let mut like: HashMap<&str, usize> = HashMap::new();
    let mut same: HashMap<&(String, String), usize> = HashMap::new();
    let mut at = 0;
    for n in tops.iter_mut() {
        each(n, &mut at, &mut |i, _| {
            *like.entry(&ids[i].0).or_default() += 1;
            *same.entry(&ids[i]).or_default() += 1;
        });
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut at = 0;
    for n in tops.iter_mut() {
        each(n, &mut at, &mut |i, attrs| {
            let (content, under) = &ids[i];
            let place = seen.entry(content).or_default();
            *place += 1;
            let id = if like[content.as_str()] == 1 {
                format!("s2-{content}")
            } else if same[&ids[i]] == 1 {
                format!("s2-{content}~{under}")
            } else {
                format!("s2-{content}-{place}")
            };
            attrs.insert("view-id".into(), json!(id));
        });
    }
}

// ---- The frame ----------------------------------------------------------------------------------

/// A window's tree on its way: the window's own node, what the converter leaves of the window (itself,
/// when it says something, else its nodes) and its alerts.
struct Read {
    window: Window,
    root: Node,
    tops: Vec<Am>,
    modals: Vec<Am>,
}

impl Read {
    /// The window with what is left as its tree: under its own node, which has no `$` (AutoMobile's
    /// tree has no such node), or the window's node as AutoMobile's when it stayed.
    fn window(self) -> Window {
        let Read { window, root: own, tops, modals } = self;
        let stayed = tops.first().is_some_and(|t| t.node.key == own.key);
        let mut nodes: Vec<Node> = tops.into_iter().chain(modals).map(node_of).collect();
        let mut root = if stayed && nodes.len() == 1 {
            nodes.remove(0)
        } else {
            let key = if stayed { BARE_ROOT.to_owned() } else { own.key.clone() };
            Node { key, children: nodes, ..own }
        };
        renumber(&mut root);
        Window { root: Some(root), ..window }
    }
}

fn node_of(am: Am) -> Node {
    Node { automobile: am.attrs, extras: am.extras, children: am.children.into_iter().map(node_of).collect(), ..am.node }
}

/// `observe`, an iOS observe frame as JSON, as AutoMobile's hierarchy of the app in front.
///
/// The windows are those of the tree AutoMobile's runner reads (`ios_identity`): the app in front's,
/// with its keyboard (a view service it hosts is in its own window there), and an alert SpringBoard shows over it (that alert
/// only); SpringBoard's own when no app is in front. They go back to front, and one with nothing left is
/// left out. A window's alerts and sheets come after its other nodes. A root without `$` only holds a
/// window's nodes: AutoMobile's tree has its children where it stands. One with `$` is a window
/// AutoMobile keeps, for its identifier.
///
/// The envelope keeps every member it had but `windows`, and says `view`, `focus` (null when its node
/// went) and `primary_window` (the app in front, AutoMobile's `packageName`).
pub fn view(observe: &Value) -> Result<Value, String> {
    let frame = ObserveFrame::from_value(observe)?;
    if let Some(view) = &frame.view {
        return Err(format!("this frame is already the {} view", view.name));
    }
    let list = |name: &str| observe.get(name).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let id = |w: &Value| w.get("id").and_then(Value::as_i64);
    let front = ios_identity::front_windows(list("windows"), list("errors"));
    let (bundle, front) = front.map_or_else(Default::default, |(b, windows)| (Some(b), windows));
    let shell_in_front = bundle.as_deref().is_some_and(is_shell);
    // The keyboard may be a hosted view service's. The service's own windows aren't read: the host's
    // window holds the same nodes where the service draws them.
    let app = |w: &Value| w.get("app").and_then(Value::as_str).map(str::to_owned);
    let apps: HashSet<String> = front.iter().filter_map(|w| app(w)).collect();
    let main: Vec<i64> = front.iter().filter(|w| shell_in_front || app(w) == bundle).filter_map(|w| id(w)).collect();
    let display = frame.displays.first();
    let screen = Screen {
        width: display.map_or(f64::INFINITY, |d| f64::from(d.width)),
        height: display.map_or(f64::INFINITY, |d| f64::from(d.height)),
        scale: display.map(|d| d.scale).filter(|s| *s > 0.0).unwrap_or(1.0),
    };

    let mut reads: Vec<Read> = Vec::new();
    for w in &frame.windows {
        let Some(mut root) = w.root.clone() else { continue };
        let whole = main.contains(&w.id) || (w.kind == "keyboard" && w.app.as_ref().is_some_and(|a| apps.contains(a)));
        let over = !shell_in_front && w.kind != "keyboard" && w.app.as_deref().is_some_and(is_shell);
        if !whole && !over {
            continue;
        }
        let mut modals = Vec::new();
        take_modals(&mut root, &mut modals);
        if !whole {
            root.children.clear();
        }
        let read = |n: &Node| filter(build(n, screen), false);
        let tops = if whole { read(&root) } else { Vec::new() };
        let modals: Vec<Am> = modals.iter().filter(|m| included(m, screen)).flat_map(read).collect();
        root.children.clear();
        if !tops.is_empty() || !modals.is_empty() {
            reads.push(Read { window: w.clone(), root, tops, modals });
        }
    }
    reads.sort_by_key(|r| (r.window.layer, r.window.id));

    // `stampWindowLayers`: the alerts aren't a window's nodes there.
    let count = reads.iter().filter(|r| !r.tops.is_empty()).count();
    if count >= 2 {
        for (behind, r) in reads.iter_mut().filter(|r| !r.tops.is_empty()).enumerate() {
            for top in &mut r.tops {
                top.extras.insert(WINDOW_LAYER.into(), json!((count - 1 - behind).to_string()));
            }
        }
    }
    let (mut tops, mut alerts): (Vec<&mut Am>, Vec<&mut Am>) = Default::default();
    for r in &mut reads {
        tops.extend(r.tops.iter_mut());
        alerts.extend(r.modals.iter_mut());
    }
    tops.append(&mut alerts);
    assign_view_ids(&mut tops);

    let kept: Vec<Window> = reads.into_iter().map(Read::window).collect();
    let primary = main
        .iter()
        .filter_map(|id| frame.windows.iter().find(|w| w.id == *id))
        .find(|w| w.focused)
        .map(|w| w.id)
        .or_else(|| main.first().copied())
        .map(|window| PrimaryWindow { window, app: bundle });
    let mut out = observe.clone();
    out["view"] = json!({"name": AUTOMOBILE, "display": display.map_or(0, |d| d.id), "api": null});
    out["focus"] = json_of(&frame.focus.clone().filter(|f| holds(&kept, f.window, &f.node)))?;
    out["primary_window"] = json_of(&primary)?;
    out["windows"] = Value::Array(written(&kept)?);
    Ok(out)
}

#[cfg(test)]
#[path = "ios_automobile_tests.rs"]
mod tests;
