//! A Wear OS watch's notification stream (#3712, part of #2471): the cards, the shy alert over
//! another app, the expanded card's action targets, the reply input and the dismiss X a swipe
//! reveals, read from the accessibility tree.
//!
//! A watch has no shade. Its notifications are Wear SystemUI's (`com.google.android.clockwork.sysui`)
//! stream, a scrolling list of clickable cards; tapping a card expands it in place, and a horizontal
//! swipe on a card reveals its X (dismiss) button. Everything here is pure over [`A11yNode`]: the
//! caller reads the tree (`uiautomator dump` or simee's own reader) and decides which gesture to
//! send next. The reading follows AutoMobile's `watchHierarchy.ts` (commit `70ee1eb20e`) and its
//! Wear OS 7 captures in `testdata/wear-tray/`.
//!
//! The tree's children of the root are the screen's windows. A node's owner is its own `package`
//! field (`uiautomator` stamps one on every node), else its parent's, else the root's; a reader of
//! a capture that carries no per-node package stamps each window's package on its top node.

use std::collections::HashSet;

use sim_core::a11y::{A11yNode, Bounds, Role};

/// The package that draws the notification stream, the alerts and the app list.
pub const WEAR_SYSTEM_UI: &str = "com.google.android.clockwork.sysui";

/// Where the stream's own nodes carry their id (`<package>:id/trayview_container`).
const TRAY_CONTAINER: &str = "com.google.android.clockwork.sysui:id/trayview_container";

/// What a card's app-name node is called. Cards carry it unprefixed, unlike the alert's.
const CARD_APP_NAME: &str = "full_view_app_name";

/// The share of the screen's width and height an alert must cover to be a full-screen alert.
const FULL_ALERT_COVER_PERCENT: i64 = 75;

/// Nodes in this subtree, itself first.
fn subtree(node: &A11yNode) -> Vec<&A11yNode> {
    let mut out = Vec::new();
    collect(node, &mut out);
    out
}

fn collect<'a>(node: &'a A11yNode, out: &mut Vec<&'a A11yNode>) {
    out.push(node);
    for child in &node.children {
        collect(child, out);
    }
}

fn contains(outer: &A11yNode, inner: &A11yNode) -> bool {
    subtree(outer).iter().any(|n| std::ptr::eq(*n, inner))
}

/// Whether a resource id is `short` or ends in `:id/short`.
fn id_is(node: &A11yNode, short: &str) -> bool {
    node.identifier.as_deref().is_some_and(|id| id == short || id.strip_suffix(short).is_some_and(|rest| rest.ends_with(":id/")))
}

fn id_ends_with(node: &A11yNode, suffix: &str) -> bool {
    node.identifier.as_deref().is_some_and(|id| id.ends_with(suffix))
}

fn clickable(node: &A11yNode) -> bool {
    node.actions.iter().any(|a| a == "click")
}

fn scrollable(node: &A11yNode) -> bool {
    node.actions.iter().any(|a| a == "scroll")
}

/// The text a node shows: a field's typed value, else its label. Blank text is no text.
fn shown_text(node: &A11yNode) -> Option<&str> {
    let text = if node.role == Role::TextField { node.value.as_deref() } else { node.label.as_deref() };
    text.filter(|t| !t.trim().is_empty())
}

/// The nodes SystemUI owns, in pre-order (each window's tree in turn).
fn owned_nodes(root: &A11yNode) -> Vec<&A11yNode> {
    let fallback = root.native.get("package").and_then(|p| p.as_str());
    let mut out = Vec::new();
    for window in &root.children {
        collect_owned(window, fallback, &mut out);
    }
    out
}

fn collect_owned<'a>(node: &'a A11yNode, inherited: Option<&str>, out: &mut Vec<&'a A11yNode>) {
    let own = node.native.get("package").and_then(|p| p.as_str()).filter(|p| !p.is_empty());
    let owner = own.or(inherited);
    if owner == Some(WEAR_SYSTEM_UI) {
        out.push(node);
    }
    for child in &node.children {
        collect_owned(child, owner, out);
    }
}

fn is_owned(owned: &[&A11yNode], node: &A11yNode) -> bool {
    owned.iter().any(|n| std::ptr::eq(*n, node))
}

/// Every node of every window, in pre-order.
fn all_nodes(root: &A11yNode) -> Vec<&A11yNode> {
    root.children.iter().flat_map(subtree).collect()
}

/// Whether the screen's top window is Wear SystemUI's: the stream, an alert or the app list, as
/// opposed to an app or the watch face in front.
pub fn is_wear_hierarchy(root: &A11yNode) -> bool {
    let owned = owned_nodes(root);
    root.children.iter().any(|window| is_owned(&owned, window))
}

/// How an alert is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    /// The alert covers the watch.
    Full,
    /// A heads-up strip over another app: Back must not leave that app.
    Shy,
}

/// A notification alert over whatever the watch shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub kind: AlertKind,
    pub app_label: Option<String>,
    pub texts: Vec<String>,
}

fn covers_screen(bounds: Option<Bounds>, screen: Option<Bounds>) -> bool {
    let (Some(b), Some(s)) = (bounds, screen) else { return false };
    if s.width <= 0 || s.height <= 0 {
        return false;
    }
    let overlap = |lo: i32, len: i32, slo: i32, slen: i32| i64::from((lo + len).min(slo + slen) - lo.max(slo));
    overlap(b.x, b.width, s.x, s.width) * 100 >= i64::from(s.width) * FULL_ALERT_COVER_PERCENT
        && overlap(b.y, b.height, s.y, s.height) * 100 >= i64::from(s.height) * FULL_ALERT_COVER_PERCENT
}

/// The alert showing, if any. A full alert covers at least three quarters of the screen's width and
/// height; the shy form (a heads-up icon, or a full view that is only a strip) is reported as
/// [`AlertKind::Shy`].
pub fn alert(root: &A11yNode) -> Option<Alert> {
    let owned = owned_nodes(root);
    // A heads-up window can be only a bottom strip: the largest window is the screen.
    let screen = root.children.iter().filter_map(|w| w.bounds).max_by_key(Bounds::area);
    let mut shy = false;
    for node in root.children.iter().flat_map(subtree).filter(|n| is_owned(&owned, n)) {
        if id_is(node, "hun_icon_container") {
            shy = true;
        }
        if !id_is(node, "full_view_container") {
            continue;
        }
        shy = true;
        if !covers_screen(node.bounds, screen) {
            continue;
        }
        let nodes = subtree(node);
        let app = nodes.iter().find(|n| id_is(n, "full_view_app_name")).copied();
        return Some(Alert {
            kind: AlertKind::Full,
            app_label: app.and_then(shown_text).map(str::to_string),
            texts: nodes
                .iter()
                .filter(|n| app.is_none_or(|a| !std::ptr::eq(**n, a)))
                .filter_map(|n| shown_text(n))
                .filter(|t| *t != "Now")
                .map(str::to_string)
                .collect(),
        });
    }
    shy.then(|| Alert { kind: AlertKind::Shy, app_label: None, texts: Vec::new() })
}

/// The Wear app list, where the open swipe does nothing.
pub fn is_app_list(root: &A11yNode) -> bool {
    let owned = owned_nodes(root);
    all_nodes(root).into_iter().any(|n| is_owned(&owned, n) && id_is(n, "appsList"))
}

fn is_tray_container(node: &A11yNode) -> bool {
    node.identifier.as_deref() == Some(TRAY_CONTAINER) && scrollable(node)
}

/// The node that holds the stream: SystemUI's "Notifications" node over the scrolling tray.
pub fn stream_root(root: &A11yNode) -> Option<&A11yNode> {
    let owned = owned_nodes(root);
    all_nodes(root)
        .into_iter()
        .find(|n| is_owned(&owned, n) && n.label.as_deref() == Some("Notifications") && subtree(n).into_iter().any(is_tray_container))
}

/// One notification card in the stream.
#[derive(Clone, Debug)]
pub struct Card<'a> {
    pub app_label: String,
    pub title: Option<String>,
    pub body: Option<String>,
    /// Every text the card shows, header and actions included.
    pub texts: Vec<String>,
    pub bounds: Bounds,
    pub node: &'a A11yNode,
}

fn read_card(node: &A11yNode) -> Option<Card<'_>> {
    let nodes = subtree(node);
    let app = nodes.iter().find(|n| n.identifier.as_deref() == Some(CARD_APP_NAME)).copied()?;
    let bounds = node.bounds?;
    // The header is the app name and its sibling timestamp, neither content. On Wear OS 7 the app
    // name, time, title and body are siblings under the card, so the app's parent is a wrapper
    // (dropped, but not its descendants) only when it is below the card.
    let parent = nodes.iter().find(|n| n.children.iter().any(|c| std::ptr::eq(c, app))).copied();
    let time = parent.and_then(|p| p.children.iter().position(|c| std::ptr::eq(c, app)).and_then(|i| p.children.get(i + 1)));
    let mut header: Vec<&A11yNode> = subtree(app);
    header.extend(time.map(subtree).unwrap_or_default());
    header.extend(parent.filter(|p| !std::ptr::eq(*p, node)));
    // An expanded card's Reply and Archive actions are clickable rows inside it, not its content.
    let actions: Vec<&A11yNode> = nodes.iter().filter(|n| !std::ptr::eq(**n, node) && clickable(n)).flat_map(|n| subtree(n)).collect();
    let in_set = |set: &[&A11yNode], n: &A11yNode| set.iter().any(|s| std::ptr::eq(*s, n));
    let content: Vec<&str> = nodes.iter().filter(|n| !in_set(&header, n) && !in_set(&actions, n)).filter_map(|n| shown_text(n)).collect();
    Some(Card {
        app_label: shown_text(app).unwrap_or_default().to_string(),
        title: content.first().map(|t| t.to_string()),
        body: Some(content.iter().skip(1).copied().collect::<Vec<_>>().join("\n")).filter(|b| !b.is_empty()),
        texts: nodes.iter().filter_map(|n| shown_text(n)).map(str::to_string).collect(),
        bounds,
        node,
    })
}

/// The stream's cards, top to bottom: each clickable SystemUI node under the stream that has an app
/// name.
pub fn notifications(root: &A11yNode) -> Vec<Card<'_>> {
    let owned = owned_nodes(root);
    let Some(stream) = stream_root(root) else { return Vec::new() };
    subtree(stream).into_iter().filter(|n| is_owned(&owned, n) && clickable(n)).filter_map(read_card).collect()
}

/// Where the stream is scrolled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    Top,
    Scrolled,
    /// No stream, or a capture that doesn't list accessibility actions.
    Unknown,
}

/// Where the stream is scrolled. Its collection node offers `scroll_backward` only once it has
/// scrolled away from the top; a tree without accessibility actions (a `uiautomator` dump lists
/// only `click`, `long_click` and `scroll`) says nothing.
pub fn stream_scroll(root: &A11yNode) -> Scroll {
    let Some(stream) = stream_root(root) else { return Scroll::Unknown };
    let collections: Vec<&A11yNode> = subtree(stream).into_iter().filter(|n| !is_tray_container(n) && scrollable(n)).collect();
    let lists_actions = |n: &&A11yNode| n.actions.iter().any(|a| !matches!(a.as_str(), "click" | "long_click" | "scroll"));
    if collections.is_empty() || !collections.iter().all(lists_actions) {
        return Scroll::Unknown;
    }
    if collections.iter().any(|n| n.actions.iter().any(|a| a == "scroll_backward")) { Scroll::Scrolled } else { Scroll::Top }
}

/// Which edges of the stream's viewport cut a card off. A card taller than the viewport touches
/// both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipEdges {
    pub top: bool,
    pub bottom: bool,
}

/// The viewport edges that cut `card` off. The visible slice of a clipped card is not its true
/// extent, so a swipe aimed at its center can miss it or leave the stream.
pub fn card_clip_edges(root: &A11yNode, card: &Card<'_>) -> ClipEdges {
    let viewport = stream_root(root).and_then(|s| s.bounds);
    ClipEdges {
        top: viewport.is_some_and(|v| card.bounds.y <= v.y),
        bottom: viewport.is_some_and(|v| card.bounds.y + card.bounds.height >= v.y + v.height),
    }
}

/// Whether the viewport cuts `card` off at its top or bottom edge.
pub fn card_clipped(root: &A11yNode, card: &Card<'_>) -> bool {
    let edges = card_clip_edges(root, card);
    edges.top || edges.bottom
}

/// Whether a card is the one a request names: the app label when given, and each of title and body
/// as a case-insensitive substring of some text the card shows.
pub fn card_matches(card: &Card<'_>, app_label: Option<&str>, title: Option<&str>, body: Option<&str>) -> bool {
    let shows = |needle: &str| {
        let needle = needle.to_lowercase();
        card.texts.iter().any(|t| t.to_lowercase().contains(&needle))
    };
    app_label.is_none_or(|a| card.app_label == a) && title.is_none_or(shows) && body.is_none_or(shows)
}

/// The clickable target for `node`: itself when clickable, else its nearest clickable ancestor
/// inside `scope`.
fn clickable_target<'a>(scope: &'a A11yNode, node: &'a A11yNode) -> Bounds {
    let mut best = node;
    let mut path = Vec::new();
    find_path(scope, node, &mut path);
    if !clickable(node)
        && let Some(parent) = path.iter().rev().find(|a| clickable(a))
    {
        best = parent;
    }
    best.bounds.unwrap_or_default()
}

fn find_path<'a>(at: &'a A11yNode, target: &A11yNode, path: &mut Vec<&'a A11yNode>) -> bool {
    if std::ptr::eq(at, target) {
        return true;
    }
    path.push(at);
    if at.children.iter().any(|c| find_path(c, target, path)) {
        return true;
    }
    path.pop();
    false
}

/// The stream's "Clear all" footer. A card titled "Clear all" never stands in for it.
pub fn clear_all(root: &A11yNode) -> Option<Bounds> {
    let stream = stream_root(root)?;
    let cards: Vec<&A11yNode> = notifications(root).iter().flat_map(|c| subtree(c.node)).collect();
    let found =
        subtree(stream).into_iter().find(|n| !cards.iter().any(|c| std::ptr::eq(*c, *n)) && n.label.as_deref() == Some("Clear all"))?;
    Some(clickable_target(stream, found))
}

/// The dismiss (X) button a swipe revealed beside `card`. Wear OS 7 reveals the X and settings
/// buttons only on a horizontal swipe, so the card is gone once the X is tapped. The button must
/// share the swiped card's row, so another card's revealed buttons are never tapped.
pub fn revealed_dismiss(root: &A11yNode, card: &Card<'_>) -> Option<Bounds> {
    let stream = stream_root(root)?;
    let owned = owned_nodes(root);
    let (row_top, row_bottom) = (card.bounds.y, card.bounds.y + card.bounds.height);
    let buttons: Vec<Bounds> = subtree(stream)
        .into_iter()
        .filter(|n| is_owned(&owned, n) && id_ends_with(n, ":id/notification_str_clear_button") && clickable(n))
        .filter_map(|n| n.bounds)
        .filter(|b| b.y < row_bottom && b.y + b.height > row_top)
        .collect();
    match buttons[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// The cards expanded in place: clickable nodes with clickable rows inside (Wear OS 7 shows a
/// card's Reply and Archive actions that way, and keeps the stream root in the tree). Found by
/// structure, not by the card's header, which scrolls out of the capture while its actions are on
/// screen.
fn expanded_cards(root: &A11yNode) -> Vec<&A11yNode> {
    let Some(stream) = stream_root(root) else { return Vec::new() };
    let owned = owned_nodes(root);
    let expanded: Vec<&A11yNode> = subtree(stream)
        .into_iter()
        .filter(|n| is_owned(&owned, n) && clickable(n) && subtree(n).into_iter().any(|c| !std::ptr::eq(c, *n) && clickable(c)))
        .collect();
    expanded.iter().copied().filter(|n| !expanded.iter().any(|o| !std::ptr::eq(*o, *n) && contains(o, n))).collect()
}

/// Whether a card is expanded in the stream.
pub fn has_expanded_card(root: &A11yNode) -> bool {
    !expanded_cards(root).is_empty()
}

/// The one node under `scope` labeled `text` (case-sensitive), as the target to tap.
fn unique_target(scope: &A11yNode, text: &str) -> Option<Bounds> {
    let mut matches = subtree(scope).into_iter().filter(|n| n.label.as_deref() == Some(text));
    let first = matches.next()?;
    matches.next().is_none().then(|| clickable_target(scope, first))
}

/// The clickable target labeled `text` after a card was tapped. Wear OS 7 expands the card in
/// place, so the search stays inside the one expanded card and an identical label on another card
/// is never returned. Without a readable stream, only a SystemUI window with exactly one such
/// target answers.
pub fn expanded_target(root: &A11yNode, text: &str) -> Option<Bounds> {
    if stream_root(root).is_some() {
        return match expanded_cards(root)[..] {
            [card] => unique_target(card, text),
            _ => None,
        };
    }
    let owned = owned_nodes(root);
    let targets: Vec<Bounds> = root.children.iter().filter(|w| is_owned(&owned, w)).filter_map(|w| unique_target(w, text)).collect();
    match targets[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// Gboard's remote-input field, rather than an arbitrary editable notification node.
pub fn reply_input(root: &A11yNode) -> bool {
    let nodes = all_nodes(root);
    ["wear_remote_input", "extract_edit_text"].iter().all(|suffix| nodes.iter().any(|n| id_ends_with(n, &format!(":id/{suffix}"))))
}

/// The text committed to the reply field, whitespace kept. `None` when there is no field, or the
/// captures of the field (the IME window appears twice in some trees) disagree.
pub fn reply_text(root: &A11yNode) -> Option<String> {
    let texts: HashSet<&str> =
        all_nodes(root).into_iter().filter(|n| id_is(n, "extract_edit_text")).map(|n| n.value.as_deref().unwrap_or("")).collect();
    match texts.into_iter().collect::<Vec<_>>()[..] {
        [one] => Some(one.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
