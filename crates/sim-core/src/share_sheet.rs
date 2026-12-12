//! The targets of an open share sheet, read from an observe frame (#3790, part of #2416).
//! A port of AutoMobile's `androidShareSheet.ts` and `iosShareSheet.ts`, against its captures of
//! the Android chooser (API 30, 34, 37 collapsed and expanded) and iOS 26 and 27's
//! `UIActivityViewController` (`ondevice/test/fixtures/shareSheet/`). Reading only: tapping a
//! target and dismissing the sheet are a method's.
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

use crate::a11y::Bounds;
use crate::a11y::wire::{Node, ObserveFrame, Window};

const INTENT_RESOLVER: &str = "com.android.intentresolver";
const SUGGESTED_APPS: &str = "com.android.intentresolver:id/suggested_apps_container";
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
}

/// A share sheet in a frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    pub kind: SheetKind,
    /// The visible targets, in tree order.
    pub targets: Vec<ShareTarget>,
    /// Whether the sheet is collapsed and offers `expand` (Android).
    pub collapsed: bool,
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

fn android_sheet(window: &Window) -> Option<Sheet> {
    let root = window.root.as_ref()?;
    let host = window.app.as_deref().or_else(|| native_str(root, "package"))?;
    if host != "android" && host != INTENT_RESOLVER {
        return None;
    }
    let (mut header, mut list, mut expandable, mut button_bar) = (None, None, false, false);
    for n in root.walk().into_iter().filter(|n| visible(n)) {
        match id(n) {
            Some("android:id/chooser_header") => header = Some(n),
            // The drawer layout offers "expand" only while collapsed.
            Some("android:id/contentPanel") => expandable = n.actions.iter().any(|a| a == "expand"),
            Some("android:id/resolver_list") => list = Some(n),
            Some("android:id/button_always" | "android:id/button_once") => button_bar = true,
            _ => {}
        }
    }
    // A VIEW resolver has a resolver list too, with its button bar where the chooser has the header.
    let (_, list) = header.zip(list).filter(|_| !button_bar)?;
    list.bounds?;
    let mut targets = Vec::new();
    let scope = Scope { host, list, in_list: false, depth_in_list: 0, action_row: false, suggested: false, position: None };
    collect_android(root, &scope, &mut targets);
    Some(Sheet {
        kind: if host == INTENT_RESOLVER { SheetKind::AndroidIntentresolver } else { SheetKind::AndroidLegacy },
        targets,
        collapsed: expandable,
    })
}

/// What a node inherits from the nodes above it.
#[derive(Clone, Copy)]
struct Scope<'a> {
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
        let row = if is_action { action_row(n) } else { target_row(n, &scope) };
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

fn action_row(n: &Node) -> Option<ShareTarget> {
    let label = node_label(n)?;
    Some(ShareTarget {
        title: label.clone(),
        label,
        kind: TargetKind::Action,
        app_id: None,
        position: None,
        suggested: false,
        bounds: tappable_bounds(n)?,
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
    let container = root
        .walk()
        .into_iter()
        .rfind(|n| id(n) == Some("ShareSheet.RemoteContainerView"))
        .filter(|n| n.bounds.is_some_and(|b| b.area() > 0))?;
    let targets = container.walk().into_iter().filter_map(ios_row).collect();
    Some(Sheet { kind: SheetKind::IosActivityViewController, targets, collapsed: false })
}

fn ios_row(n: &Node) -> Option<ShareTarget> {
    let cell = id(n).filter(|i| matches!(*i, "shareCell" | "actionGroupCell"))?;
    if native_str(n, "class") != Some("UITableViewCell") || !clickable(n) {
        return None;
    }
    // UIKit puts the target's title first and the publisher second, both with one id; iOS 27's
    // app cells are leaves whose own text is the title.
    let title_label = n.children.iter().find(|c| native_str(c, "class") == Some("UILabel") && id(c) == Some("cellTitleLabel"));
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
    })
}

#[cfg(test)]
mod tests;
