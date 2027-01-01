//! The targets of an open share sheet, read from an observe frame (#3790, part of #2416).
//! A port of AutoMobile's `androidShareSheet.ts` and `iosShareSheet.ts`, against its captures of
//! the Android chooser (API 30, 34, 37 collapsed and expanded) and iOS 26 and 27's
//! `UIActivityViewController` (`ondevice/test/fixtures/shareSheet/`). Reading only: tapping a
//! target and dismissing the sheet are `share_sheet`'s (#4100).
//!
//! - Android: the chooser is `android:id/chooser_header` over `android:id/resolver_list` in a window
//!   of `android` (API 30) or `com.android.intentresolver`. A VIEW resolver has a resolver list
//!   too, but a button bar (`button_once`, `button_always`) instead of the sharesheet header, so it
//!   is not a share sheet. A clickable row inside the list is a target (`direct` for a Direct Share
//!   row, `app` otherwise); the chooser's own Copy button is an `action`.
//! - iOS: the window holding `ShareSheet.RemoteContainerView`; its clickable `shareCell` and
//!   `actionGroupCell` table cells are the targets, `action` for the second and for "More".
//!
//! A target's `label` is what AutoMobile selects by: the row's second line when it has one (the
//! activity's label under the app's), else its first. `title` keeps the first line.

use serde::{Deserialize, Serialize};

use sim_core::a11y::Bounds;
use sim_core::a11y::wire::{Node, ObserveFrame, Window};

const INTENT_RESOLVER: &str = "com.android.intentresolver";
const SUGGESTED_APPS: &str = "com.android.intentresolver:id/suggested_apps_container";
const ACTIVITY_LIST: &str = "com.android.intentresolver:id/chooser_dialog_content";
const ACTION_IDS: [&str; 3] =
    ["android:id/chooser_copy_button", "com.android.intentresolver:id/copy", "com.android.intentresolver:id/reselection_action"];
/// Windows whose package never names the app a row stands for.
const FRAMEWORK_PACKAGES: [&str; 3] = ["android", INTENT_RESOLVER, "com.android.systemui"];

/// Which share sheet a frame shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SheetKind {
    /// API 31+'s `com.android.intentresolver`.
    AndroidIntentresolver,
    /// API 30's chooser in the `android` package.
    AndroidLegacy,
    /// iOS's `UIActivityViewController`.
    IosActivityViewController,
}

/// What a target is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    App,
    /// A Direct Share row: a person or conversation inside an app.
    Direct,
    /// Copy, More, Save to Files: the sheet's own actions.
    Action,
}

/// A row's place in the list's accessibility collection. It is the adapter's position, so it
/// stays the same when the list scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub row: u32,
    pub column: u32,
}

/// One target of the sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShareTarget {
    /// The second line when the row has one, else the first.
    pub label: String,
    /// The first line.
    pub title: String,
    pub kind: TargetKind,
    /// The app's package, when the row names exactly one (Android).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// The row's collection index; none on API 30, on iOS and for an action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,
    /// An intentresolver row of the suggested-apps strip, which the full list repeats.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suggested: bool,
    pub bounds: Bounds,
    /// The node a reader's action takes: its window and key.
    #[serde(skip)]
    pub node: (i64, String),
    /// Whether the row's middle is on the screen (iOS lists a table's other rows too).
    #[serde(skip)]
    pub off_screen: bool,
}

impl ShareTarget {
    /// The point to tap.
    pub fn center(&self) -> (i64, i64) {
        center(self.bounds)
    }

    /// Whether `other`, read on another page of the list, is this target: by the list's own indexes
    /// when both have them, else by everything the row says.
    pub fn is(&self, other: &ShareTarget) -> bool {
        match (self.position, other.position) {
            (Some(a), Some(b)) => a == b && self.suggested == other.suggested,
            _ => self.says_the_same(other) && self.kind == other.kind && self.app_id == other.app_id,
        }
    }

    fn says_the_same(&self, other: &ShareTarget) -> bool {
        self.label == other.label && self.title == other.title
    }
}

/// What names a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum By {
    /// Its label or its title, exactly.
    Label(String),
    /// Its app's package (Android).
    App(String),
    /// Its app's package, and the name that app goes by, for rows that name no package.
    AppNamed(String, String),
}

impl By {
    pub fn matches(&self, t: &ShareTarget) -> bool {
        match self {
            By::Label(l) => t.label == *l || t.title == *l,
            By::App(a) => t.app_id.as_deref() == Some(a),
            By::AppNamed(a, title) => t.app_id.as_ref().map_or(t.title == *title, |id| id == a),
        }
    }
}

/// `rows` without the suggested ones a row of the full list repeats: one target shown twice.
pub fn without_repeats(rows: Vec<ShareTarget>) -> Vec<ShareTarget> {
    let listed: Vec<ShareTarget> = rows.iter().filter(|t| !t.suggested).cloned().collect();
    rows.into_iter().filter(|t| !t.suggested || !listed.iter().any(|l| l.says_the_same(t))).collect()
}

fn center(b: Bounds) -> (i64, i64) {
    (i64::from(b.x) + i64::from(b.width) / 2, i64::from(b.y) + i64::from(b.height) / 2)
}

/// A share sheet in a frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    pub kind: SheetKind,
    /// The visible targets, in tree order.
    pub targets: Vec<ShareTarget>,
    /// Whether the sheet is collapsed and offers `expand` (Android).
    pub collapsed: bool,
    /// What a drag opens the sheet by (Android's header), and its list.
    #[serde(skip)]
    pub handle: Option<Bounds>,
    #[serde(skip)]
    pub list: Option<Bounds>,
    /// What a reader's action opens a collapsed sheet by, and turns its list's pages by, where each is offered (Android):
    /// a screen reader takes the drags for itself.
    #[serde(skip)]
    pub expander: Option<(i64, String)>,
    #[serde(skip)]
    pub forward: Option<(i64, String)>,
    #[serde(skip)]
    pub backward: Option<(i64, String)>,
    /// Where a tap closes the sheet (iOS: the part of the dimmed region the sheet leaves free).
    #[serde(skip)]
    pub outside: Option<(i64, i64)>,
}

impl Sheet {
    /// The visible targets `by` names, one that is shown twice once.
    pub fn matching(&self, by: &By) -> Vec<ShareTarget> {
        without_repeats(self.targets.iter().filter(|t| by.matches(t)).cloned().collect())
    }
}

/// The targets of the share sheet in `frame`, if one is open.
pub fn detect(frame: &ObserveFrame) -> Option<Vec<ShareTarget>> {
    detect_sheet(frame).map(|s| s.targets)
}

/// The share sheet in `frame`: the first window, topmost first, that holds one.
pub fn detect_sheet(frame: &ObserveFrame) -> Option<Sheet> {
    frame.windows.iter().find_map(|w| match frame.platform.as_str() {
        "ios" => ios_sheet(w),
        _ => android_sheet(w),
    })
}

/// What Android asks after a target with more than one activity (Gmail's Chat and Gmail) is tapped:
/// the names in the small list the chooser opens over the sheet. Empty when it asks nothing.
pub fn activity_choices(frame: &ObserveFrame) -> Vec<String> {
    let roots = frame.windows.iter().filter(|w| w.app.as_deref() == Some(INTENT_RESOLVER)).filter_map(|w| w.root.as_ref());
    let Some(asks) = roots.flat_map(Node::walk).find(|n| id(n) == Some(ACTIVITY_LIST)) else { return Vec::new() };
    asks.walk().into_iter().filter(|n| id(n) == Some("android:id/text")).filter_map(|n| n.label.clone()).collect()
}

// ---- Node accessors -----------------------------------------------------------------------------

fn flags(n: &Node) -> Option<Vec<&str>> {
    Some(n.native.get("flags")?.as_array()?.iter().filter_map(|f| f.as_str()).collect())
}

fn has_flag(n: &Node, name: &str) -> bool {
    flags(n).is_some_and(|f| f.contains(&name))
}

/// Android lists the flags that are set, so a node with a `flags` list and no `visible_to_user` is
/// hidden; a node with no list (iOS, a `uiautomator` dump) is not.
fn visible(n: &Node) -> bool {
    flags(n).is_none_or(|f| f.contains(&"visible_to_user"))
}

fn clickable(n: &Node) -> bool {
    has_flag(n, "clickable") || n.actions.iter().any(|a| a == "click")
}

fn native_str<'a>(n: &'a Node, key: &str) -> Option<&'a str> {
    n.native.get(key)?.as_str()
}

fn trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// A node's text, else its description.
fn node_label(n: &Node) -> Option<String> {
    trimmed(native_str(n, "text")).or_else(|| trimmed(native_str(n, "desc"))).or_else(|| trimmed(n.label.as_deref()))
}

fn id(n: &Node) -> Option<&str> {
    n.identifier.as_deref().filter(|i| !i.is_empty())
}

/// A box with something to tap.
fn tappable_bounds(n: &Node) -> Option<Bounds> {
    n.bounds.filter(|b| b.width > 0 && b.height > 0 && n.enabled != Some(false))
}

fn position(n: &Node) -> Option<Position> {
    let item = n.native.get("collection_item")?;
    let index = |k: &str| item.get(k).and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok());
    Some(Position { row: index("row")?, column: index("column").unwrap_or(0) })
}

// ---- Android ------------------------------------------------------------------------------------

/// `n` as a reader's action takes it, when it offers `action`.
fn offering(window: &Window, n: &Node, action: &str) -> Option<(i64, String)> {
    n.actions.iter().any(|a| a == action).then(|| (window.id, n.key.clone()))
}

fn android_sheet(window: &Window) -> Option<Sheet> {
    let root = window.root.as_ref()?;
    let host = window.app.as_deref().or_else(|| native_str(root, "package"))?;
    if host != "android" && host != INTENT_RESOLVER {
        return None;
    }
    let (mut header, mut list, mut expander, mut button_bar) = (None, None, None, false);
    for n in root.walk().into_iter().filter(|n| visible(n)) {
        match id(n) {
            Some("android:id/chooser_header") => header = Some(n),
            // The drawer layout offers "expand" only while collapsed.
            Some("android:id/contentPanel") => expander = offering(window, n, "expand"),
            Some("android:id/resolver_list") => list = Some(n),
            Some("android:id/button_always" | "android:id/button_once") => button_bar = true,
            _ => {}
        }
    }
    // A VIEW resolver has a resolver list too, with its button bar where the chooser has the header.
    let (header, list) = header.zip(list).filter(|_| !button_bar)?;
    list.bounds?;
    let mut targets = Vec::new();
    let scope =
        Scope { window: window.id, host, list, in_list: false, depth_in_list: 0, action_row: false, suggested: false, position: None };
    collect_android(root, &scope, &mut targets);
    Some(Sheet {
        kind: if host == INTENT_RESOLVER { SheetKind::AndroidIntentresolver } else { SheetKind::AndroidLegacy },
        targets,
        collapsed: expander.is_some(),
        handle: header.bounds,
        list: list.bounds,
        expander,
        forward: offering(window, list, "scroll_forward"),
        backward: offering(window, list, "scroll_backward"),
        outside: None,
    })
}

/// What a node inherits from the nodes above it.
#[derive(Clone, Copy)]
struct Scope<'a> {
    window: i64,
    host: &'a str,
    list: &'a Node,
    in_list: bool,
    /// How many levels the node is below the list.
    depth_in_list: usize,
    action_row: bool,
    suggested: bool,
    /// The collection index of the nearest indexed ancestor in the list.
    position: Option<Position>,
}

/// A depth-first walk: a node that is a target ends its branch, a hidden node's branch is skipped.
fn collect_android(n: &Node, up: &Scope, out: &mut Vec<ShareTarget>) {
    if !visible(n) {
        return;
    }
    let is_list = std::ptr::eq(n, up.list);
    let in_list = up.in_list || is_list;
    let scope = Scope {
        in_list,
        depth_in_list: if is_list { 0 } else { up.depth_in_list + 1 },
        position: if in_list { position(n).or(up.position) } else { None },
        ..*up
    };
    if clickable(n) {
        let is_action = scope.action_row || id(n).is_some_and(|i| ACTION_IDS.contains(&i));
        let row = if is_action { action_row(n, scope.window) } else { target_row(n, &scope) };
        if let Some(mut row) = row {
            if !is_action {
                row.suggested = scope.suggested;
                row.position = scope.position;
            }
            out.push(row);
            return;
        }
    }
    let below = Scope {
        action_row: up.action_row || id(n) == Some("android:id/chooser_action_row"),
        suggested: up.suggested || id(n) == Some(SUGGESTED_APPS),
        ..scope
    };
    for c in &n.children {
        collect_android(c, &below, out);
    }
}

fn action_row(n: &Node, window: i64) -> Option<ShareTarget> {
    let label = node_label(n)?;
    Some(ShareTarget {
        title: label.clone(),
        label,
        kind: TargetKind::Action,
        app_id: None,
        position: None,
        suggested: false,
        bounds: tappable_bounds(n)?,
        node: (window, n.key.clone()),
        off_screen: false,
    })
}

fn target_row(n: &Node, scope: &Scope) -> Option<ShareTarget> {
    if !scope.in_list {
        return None;
    }
    let bounds = tappable_bounds(n)?;
    // Direct Share adds a wrapper around the regular grid row; the legacy chooser adds the menu to
    // app rows only.
    let direct = if scope.host == INTENT_RESOLVER { scope.depth_in_list >= 3 } else { !has_flag(n, "long_clickable") };
    let (mut title, mut second) = (None, None);
    let mut packages: Vec<String> = Vec::new();
    for c in n.walk().into_iter().filter(|c| visible(c)) {
        match id(c) {
            Some("android:id/text1") => title = node_label(c),
            Some("android:id/text2") => second = node_label(c),
            _ => {}
        }
        for p in row_packages(c, scope.host) {
            if !packages.contains(&p) {
                packages.push(p);
            }
        }
    }
    // A placeholder's icon cell is clickable and has no title.
    let title = title?;
    Some(ShareTarget {
        label: second.unwrap_or_else(|| title.clone()),
        title,
        kind: if direct { TargetKind::Direct } else { TargetKind::App },
        app_id: if let [one] = packages.as_slice() { Some(one.clone()) } else { None },
        position: None,
        suggested: false,
        bounds,
        node: (scope.window, n.key.clone()),
        off_screen: false,
    })
}

/// The packages a node names, other than the framework's: its own, and its resource id's namespace.
fn row_packages(n: &Node, host: &str) -> Vec<String> {
    let namespace = id(n).and_then(|i| i.split_once(":id/")).map(|(ns, _)| ns).filter(|ns| !ns.is_empty());
    [native_str(n, "package"), native_str(n, "packageName"), namespace]
        .into_iter()
        .flatten()
        .filter(|p| *p != host && !FRAMEWORK_PACKAGES.contains(p) && is_package_name(p))
        .map(str::to_owned)
        .collect()
}

/// At least two Java-style segments: `[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+`.
fn is_package_name(s: &str) -> bool {
    let mut segments = s.split('.');
    let segment =
        |p: &str| p.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    segments.next().is_some_and(segment) && segments.clone().count() >= 1 && segments.all(segment)
}

// ---- iOS ----------------------------------------------------------------------------------------

fn ios_sheet(window: &Window) -> Option<Sheet> {
    let root = window.root.as_ref()?;
    let nodes = root.walk();
    let container = nodes.iter().rfind(|n| id(n) == Some("ShareSheet.RemoteContainerView"))?;
    let sheet = container.bounds.filter(|b| b.area() > 0)?;
    let targets = container.walk().into_iter().filter_map(|n| ios_row(n, window)).collect();
    let region = nodes.iter().rfind(|n| id(n) == Some("PopoverDismissRegion")).and_then(|n| n.bounds);
    Some(Sheet {
        kind: SheetKind::IosActivityViewController,
        targets,
        collapsed: false,
        handle: None,
        list: None,
        expander: None,
        forward: None,
        backward: None,
        outside: region.and_then(|r| outside(r, sheet)),
    })
}

/// A point of `region` that `sheet` doesn't cover: the region can span the screen under the sheet.
fn outside(region: Bounds, sheet: Bounds) -> Option<(i64, i64)> {
    let edges = |b: Bounds| {
        let (x, y) = (i64::from(b.x), i64::from(b.y));
        (x, y, x + i64::from(b.width), y + i64::from(b.height))
    };
    let (l, t, r, b) = edges(region);
    let (sl, st, sr, sb) = edges(sheet);
    let covered = |(x, y): (i64, i64)| (sl..=sr).contains(&x) && (st..=sb).contains(&y);
    [(l, t, r, b), (l, t, r, b.min(st)), (l, t.max(sb), r, b), (l, t, r.min(sl), b), (l.max(sr), t, r, b)]
        .into_iter()
        .filter(|(l, t, r, b)| r > l && b > t)
        .map(|(l, t, r, b)| (l + (r - l) / 2, t + (b - t) / 2))
        .find(|p| !covered(*p))
}

fn ios_row(n: &Node, window: &Window) -> Option<ShareTarget> {
    let cell = id(n).filter(|i| matches!(*i, "shareCell" | "actionGroupCell"))?;
    // A table's cell, or in iOS 27.2 a collection's (`UIShareGroupActivityCell`).
    if !native_str(n, "class").is_some_and(|c| c.ends_with("Cell")) || !clickable(n) {
        return None;
    }
    // UIKit puts the target's title first and the publisher second, both with one id; iOS 27's
    // app cells are leaves whose own text is the title.
    let title_label = n.walk().into_iter().find(|c| native_str(c, "class") == Some("UILabel") && id(c) == Some("cellTitleLabel"));
    let title = trimmed(title_label.unwrap_or(n).label.as_deref())?;
    let bounds = n.bounds.filter(|b| b.area() > 0)?;
    Some(ShareTarget {
        kind: if cell == "actionGroupCell" || title == "More" { TargetKind::Action } else { TargetKind::App },
        label: title.clone(),
        title,
        app_id: None,
        position: None,
        suggested: false,
        bounds,
        node: (window.id, n.key.clone()),
        off_screen: !holds(window.bounds, center(bounds)) || n.native.get("visible") == Some(&serde_json::Value::Bool(false)),
    })
}

fn holds(b: Bounds, (x, y): (i64, i64)) -> bool {
    let (left, top) = (i64::from(b.x), i64::from(b.y));
    (left..left + i64::from(b.width)).contains(&x) && (top..top + i64::from(b.height)).contains(&y)
}

#[cfg(test)]
mod tests;
