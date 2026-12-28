//! An iOS frame's screen identity (#4569): AutoMobile's `deriveIosScreenIdentity`
//! (`src/features/observe/ios/IosScreenIdentity.ts`), read off the tree the frame already has, with
//! no read of the device. It is a different derivation from Android's pane title (iOS trees have
//! none): the navigation bar's title, the selected tab, an alert, sheet or popover, the focused
//! element and the keyboard, each a signal of the screen, keyed together.
//!
//! The reference's rules, which this follows (line numbers are of `IosScreenIdentity.ts`):
//!
//! - **Navigation title** (`findNavigationTitle`, 138-167): the first descendant, in pre-order, of a
//!   navigation bar (`UINavigationBar`, element type 21) that is a `_UINavigationBarTitleControl`,
//!   `UILabel` or static text (48) and has text; else the text of the last navigation bar that has any.
//! - **Selected tab** (`findSelectedTab`, 173-200): the first selected node that has the `tab` role
//!   or is a button (`UITabBarButton`, `UIButton`, element type 9) inside a tab bar (`UITabBar`, 22):
//!   its text, else its identifier. Also, unlike the reference, a selected item (`_UIFloatingTabBarItemCell`,
//!   a list item, element type 75) inside the iPad's floating tab bar (`_UIFloatingTabBar`, #4654): the
//!   reference's runner names that cell `UITableViewCell` with the role `listitem`, which its rule never
//!   accepts, so there an iPad's tab is not read. A selected list item outside that bar is no tab.
//! - **Modal** (`findModal`, 202-223): the first alert or action sheet, with the first text at or under
//!   it. Else a popover (`findPopover`, 225-255): the node whose children include
//!   `PopoverDismissRegion`, with the first label or static text among that node's other children, as
//!   `presentation: "popover"`.
//! - **Focused element** (`findFocusedElementId`, 257-271): the first focused node that has an
//!   identifier, text or class: its identifier, else its text, else its class.
//! - **Keyboard** (`isIosKeyboardVisible`, 342-357): up or not. AutoMobile reads the keyboard's
//!   classes in the same tree; a frame has its own answer for it (`keyboard.shown`, from the
//!   keyboard's window), which is used so the two never disagree.
//! - **Key** (`makeKey`, 359-371): the signals present, in the order bundle, nav, modalClass,
//!   modalTitle, presentation, tab, focus, keyboard, as a JSON array of `[name, value]` pairs.
//! - **Confidence** (`confidence`, 373-381): `high` with a modal class, a navigation title or a
//!   popover; else `medium` with a selected tab, a focused element or the keyboard; else `low`.
//! - **Nothing usable** (`deriveIosScreenIdentity`, 407-418): without any of those signals (the bundle
//!   id alone is not one) there is no identity, `None`, never a guess.
//!
//! What AutoMobile's runner (`ios/control-proxy/Sources/CtrlProxy`, at auto-mobile `ef05c5ab8`) gives the
//! reference, and how a frame answers it:
//!
//! - **The tree is one app's, all its windows.** The runner snapshots the foreground app, which holds
//!   every window of it, and `getSystemAlerts` (`ElementLocator+Snapshot.swift:107`, called at
//!   `ElementLocator.swift:568`, appended at `:585-590`) takes the alerts and sheets out of that tree
//!   (`shouldIncludeSnapshotChild`) and appends them last, then SpringBoard's (a snapshot of SpringBoard
//!   on each capture of another app, `collectAlertElements`), all under the app's bundle id. So here:
//!   the bundle is the foreground app's, its windows (kinds `app` and `alert`) are read in the frame's
//!   order with their alerts and sheets left out, then those alerts, then SpringBoard's alerts. For the
//!   location prompt over Maps that is bundle `com.apple.Maps`, the alert's class and title, `high`.
//!   An app in front whose read failed (a frame's `errors` name it, none of its windows were read) is still
//!   the foreground, as `foreground`'s `ios_front` has it: its bundle keys the SpringBoard alerts over it.
//!   An app's `alert` windows are read after its other windows (the app's own order).
//!   With no app in front (the Home Screen, the lock screen) the foreground is SpringBoard, whose own
//!   windows are the tree, as the runner reads SpringBoard's snapshot when it is the foreground app
//!   (`getSystemAlerts` runs no second snapshot then).
//! - **A view service is its host.** SafariViewService and the like are windows of their own here; the
//!   runner's host snapshot holds their content under a remote node. A frame names the host through
//!   that node's `native.remote_app`: the identity is keyed by the host app, and the service's windows
//!   are read after the host's.
//!   A service whose host can't be found is keyed by the service itself, with only its own windows: a key that
//!   never names a wrong app.
//! - **Alerts are named by element type**: `UIAlertController` for an alert (XCTest type 7), `UIActionSheet`
//!   for a sheet (type 5) (`ElementLocator+Optimization.swift:52-53`); the runner never emits an `XCUIElementType*` name, so
//!   neither does a frame, whichever rule matched (the node's element type 5 first, then 7, or an alert
//!   controller's view class: [`ios_ax::is_alert_view`](crate::ios_ax), the rule that gives a window the kind
//!   `alert`, as the recorded location prompt's views are plain groups). A node of the class
//!   `UIAlertController`, `UIAlertView` or `UIActionSheet` counts too. **A real `UIAlertController` with the
//!   action sheet style is named `UIAlertController`** (#4617): on iOS 27.2 its view is
//!   `_UIAlertControllerPhoneTVMacView` with element type 3, as an alert's is, and nothing else in the tree
//!   (class, layout, action views) tells the two apart. `UIActionSheet` is only produced for a node that says
//!   so itself (type 5 or that class).
//! - **A navigation bar with only an identifier has no title.** The reference's text is `text` or
//!   `content-desc` (`textOf`, 72-74), never the resource id; a frame's text is its `label`, so a bar with
//!   just `identifier: "Home"` (the iPad's, #4654) gives no title, and the tab alone is the identity.
//! - **A node's `text` is its `label`** (`snapshot.label`, `ElementLocator+Snapshot.swift:521-544`),
//!   trimmed; its resource id is its `identifier`.
//!
//! Differences from the reference, deliberate:
//!
//! - **Focus skips the runner's `view-id`.** The reference falls back from the resource id to
//!   `view-id`, an id the runner generates (`viewId`); that means nothing to a caller who can't see it,
//!   so a focused node with neither an identifier nor text is named by its class.
//! - **Keyboard keys are not read** (the keyboard is a window of its own here), so a key can't be the
//!   focused element or the selected tab.
//!   Nothing else is lost with it: a message bar (an `inputAccessoryView` with a focused field) is in the
//!   app's `UITextEffectsWindow`, an `app` window, on iOS 27.2, and names the focus (#4617).
//! - The reference's `UIPopoverPresentationController` class is not matched: the runner never emits it, and
//!   a popover is told by its dismiss region.
//!
//! A class matches when `native.base_class` or `native.class` is the UIKit name, or when
//! `native.automation_type` is the element type's number. Pure, no I/O; reads the frame as JSON, as
//! `wire::stamp_screen_identity` stamps it.

use serde_json::Value;

use crate::ios_ax::{is_alert_view, is_sheet_type, is_shell, springboard_hosted};
use crate::keyboard;
use crate::screen::{IdentityComponents, IdentityConfidence, IdentityPlatform, IdentitySource, ScreenIdentity};

/// `XCUIElementType` raw values the reference's class names stand for.
mod xcui {
    pub const BUTTON: i64 = 9;
    pub const NAVIGATION_BAR: i64 = 21;
    pub const TAB_BAR: i64 = 22;
    pub const CELL: i64 = 75;
    pub const STATIC_TEXT: i64 = 48;
}

/// The name the runner gives an alert element, and a sheet.
const ALERT: &str = "UIAlertController";
pub(crate) const SHEET: &str = "UIActionSheet";

fn children(n: &Value) -> &[Value] {
    n.get("children").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A string member, trimmed; an empty one is none (`asString`).
fn text_member<'a>(n: &'a Value, name: &str) -> Option<&'a str> {
    n.get(name).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
}

fn text(n: &Value) -> Option<&str> {
    text_member(n, "label")
}

fn native_str<'a>(n: &'a Value, name: &str) -> Option<&'a str> {
    n.get("native").and_then(|m| m.get(name)).and_then(Value::as_str)
}

fn automation_type(n: &Value) -> Option<i64> {
    n.get("native").and_then(|m| m.get("automation_type")).and_then(Value::as_i64)
}

/// Whether the node is of `uikit` (its base or own class) or of the element type `xcui_type`.
fn is_class(n: &Value, uikit: &[&str], xcui_type: Option<i64>) -> bool {
    uikit.iter().any(|c| native_str(n, "base_class") == Some(c) || native_str(n, "class") == Some(c))
        || xcui_type.is_some_and(|t| automation_type(n) == Some(t))
}

/// The class AutoMobile reports for a node: the UIKit base class, else the class.
fn class_of(n: &Value) -> Option<&str> {
    native_str(n, "base_class").or_else(|| native_str(n, "class")).filter(|c| !c.is_empty())
}

/// What the runner calls the node when it is an alert or a sheet.
fn modal_class(n: &Value) -> Option<&'static str> {
    modal_class_of(automation_type(n), native_str(n, "class"), native_str(n, "base_class"))
}

/// [`modal_class`] from the element type, the class and the UIKit base class.
pub(crate) fn modal_class_of(kind: Option<i64>, own: Option<&str>, base: Option<&str>) -> Option<&'static str> {
    let named = |c: &str| base == Some(c) || own == Some(c);
    // The sheet type first: an action sheet's view is an alert controller's too (`_UIAlertControllerView`).
    if is_sheet_type(kind) {
        Some(SHEET)
    } else if is_alert_view(kind, own) || named("UIAlertController") || named("UIAlertView") {
        Some(ALERT)
    } else if named("UIActionSheet") {
        Some(SHEET)
    } else {
        None
    }
}

/// A tree to read: a window's, with its alerts and sheets left out (`prune`, the runner's main tree), or
/// an alert's own subtree.
#[derive(Clone, Copy)]
struct Root<'a> {
    node: &'a Value,
    prune: bool,
}

fn kids(n: &Value, prune: bool) -> impl Iterator<Item = &Value> {
    children(n).iter().filter(move |c| !(prune && modal_class(c).is_some()))
}

/// `visit` over `n` and its descendants in pre-order, stopping when it answers `Some`.
fn find<'a, T>(n: &'a Value, prune: bool, visit: &mut impl FnMut(&'a Value) -> Option<T>) -> Option<T> {
    visit(n).or_else(|| kids(n, prune).find_map(|c| find(c, prune, visit)))
}

fn find_in<'a, T>(roots: &[Root<'a>], visit: &mut impl FnMut(&'a Value) -> Option<T>) -> Option<T> {
    roots.iter().find_map(|r| if r.prune && modal_class(r.node).is_some() { None } else { find(r.node, r.prune, visit) })
}

fn navigation_title<'a>(roots: &[Root<'a>]) -> Option<&'a str> {
    let mut fallback = None;
    let mut found = None;
    find_in::<()>(roots, &mut |bar| {
        if found.is_some() || !is_class(bar, &["UINavigationBar"], Some(xcui::NAVIGATION_BAR)) {
            return None;
        }
        fallback = text(bar).or(fallback);
        found = find(bar, false, &mut |d| {
            if is_class(d, &["_UINavigationBarTitleControl", "UILabel"], Some(xcui::STATIC_TEXT)) { text(d) } else { None }
        });
        None
    });
    found.or(fallback)
}

/// Where `selected_tab` is: inside a tab bar (`UITabBar`), or inside the iPad's floating one.
#[derive(Clone, Copy, Default)]
struct Bars {
    tab: bool,
    floating: bool,
}

fn selected_tab(n: &Value, bars: Bars, prune: bool) -> Option<&str> {
    let bars = Bars {
        tab: bars.tab || is_class(n, &["UITabBar"], Some(xcui::TAB_BAR)),
        floating: bars.floating || is_class(n, &["_UIFloatingTabBar"], None),
    };
    if n.get("selected").and_then(Value::as_bool) == Some(true) {
        let by_role = n.get("role").and_then(Value::as_str) == Some("tab");
        let by_bar = bars.tab && is_class(n, &["UITabBarButton", "UIButton"], Some(xcui::BUTTON));
        // The floating tab bar's items are list items (cells), not buttons; a selected row elsewhere is no tab.
        let by_floating = bars.floating && is_class(n, &["_UIFloatingTabBarItemCell"], Some(xcui::CELL));
        if by_role || by_bar || by_floating {
            return text(n).or_else(|| text_member(n, "identifier"));
        }
    }
    kids(n, prune).find_map(|c| selected_tab(c, bars, prune))
}

/// `(modal_class, modal_title, presentation)`.
type Modal = (Option<String>, Option<String>, Option<String>);

fn modal(roots: &[Root<'_>]) -> Modal {
    // The alerts are the roots that are not pruned: the first one.
    if let Some(alert) = roots.iter().find(|r| !r.prune).and_then(|r| modal_class(r.node).map(|c| (r.node, c))) {
        return (Some(alert.1.to_owned()), find(alert.0, false, &mut |n| text(n)).map(str::to_owned), None);
    }
    // A popover: the node whose children include the dismiss region.
    let siblings = find_in(roots, &mut |n| {
        let kids = children(n);
        let region = kids.iter().position(|c| c.get("identifier").and_then(Value::as_str) == Some("PopoverDismissRegion"))?;
        Some(kids.iter().enumerate().filter(|(i, _)| *i != region).map(|(_, c)| c).collect::<Vec<_>>())
    });
    let Some(siblings) = siblings else { return (None, None, None) };
    // The first label with text, the siblings in order, each pre-order.
    let title = siblings
        .iter()
        .find_map(|s| find(s, false, &mut |n| if is_class(n, &["UILabel"], Some(xcui::STATIC_TEXT)) { text(n) } else { None }));
    (None, title.map(str::to_owned), Some("popover".to_owned()))
}

fn focused_element(roots: &[Root<'_>]) -> Option<String> {
    find_in(roots, &mut |n| {
        if n.get("focused").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        text_member(n, "identifier").or_else(|| text(n)).or_else(|| class_of(n)).map(str::to_owned)
    })
}

fn make_key(c: &IdentityComponents) -> String {
    let parts: Vec<(&str, Option<&str>)> = vec![
        ("bundle", c.bundle_id.as_deref()),
        ("nav", c.navigation_title.as_deref()),
        ("modalClass", c.modal_class.as_deref()),
        ("modalTitle", c.modal_title.as_deref()),
        ("presentation", c.presentation.as_deref()),
        ("tab", c.selected_tab.as_deref()),
        ("focus", c.focused_element_id.as_deref()),
        ("keyboard", c.keyboard_visible.unwrap_or(false).then_some("true")),
    ];
    let pairs: Vec<Value> = parts.into_iter().filter_map(|(k, v)| Some(serde_json::json!([k, v?]))).collect();
    Value::Array(pairs).to_string()
}

fn app_of(w: &Value) -> Option<&str> {
    w.get("app").and_then(Value::as_str)
}

fn kind_of(w: &Value) -> &str {
    w.get("kind").and_then(Value::as_str).unwrap_or_default()
}

fn root_of(w: &Value) -> Option<&Value> {
    w.get("root").filter(|r| !r.is_null())
}

/// Every `native.remote_app` named in `n`, pre-order.
fn remote_apps<'a>(n: &'a Value, out: &mut Vec<&'a str>) {
    if let Some(app) = native_str(n, "remote_app") {
        out.push(app);
    }
    for c in children(n) {
        remote_apps(c, out);
    }
}

/// The alerts and sheets of `n`, outermost, in pre-order (`collectAlertElements`).
fn collect_modals<'a>(n: &'a Value, out: &mut Vec<&'a Value>) {
    if modal_class(n).is_some() {
        out.push(n);
    } else {
        for c in children(n) {
            collect_modals(c, out);
        }
    }
}

/// The app whose read failed and is in front when none was read: the first error's app that isn't
/// SpringBoard or a process it hosts (`foreground`'s `ios_front`).
fn failed_app(errors: &[Value]) -> Option<&str> {
    errors.iter().find_map(|e| e.get("app").and_then(Value::as_str).filter(|a| !is_shell(a) && !springboard_hosted(a)))
}

/// The app whose screen it is and its windows without the keyboard, in the order the runner's
/// hierarchy has them.
pub(crate) fn front_windows<'a>(windows: &'a [Value], errors: &'a [Value]) -> Option<(String, Vec<&'a Value>)> {
    let readable = |w: &Value| root_of(w).is_some() && matches!(kind_of(w), "app" | "alert");
    let flag = |w: &Value, name: &str| w.get(name).and_then(Value::as_bool).unwrap_or(false);
    let candidates: Vec<&Value> = windows.iter().filter(|w| readable(w) && app_of(w).is_some_and(|a| !is_shell(a))).collect();
    let layer = |w: &Value| w.get("layer").and_then(Value::as_i64).unwrap_or_default();
    let front = candidates
        .iter()
        .find(|w| flag(w, "focused"))
        .or_else(|| candidates.iter().find(|w| flag(w, "active")))
        .or_else(|| candidates.iter().max_by_key(|w| layer(w)))
        .and_then(|w| app_of(w));
    let mut main: Vec<&Value> = Vec::new();
    let bundle = match front {
        None => match failed_app(errors) {
            // An app whose read failed is in front, as `foreground` says (`ios_front`): the screen is its,
            // though none of its windows were read. SpringBoard's alerts, appended below, are over it.
            Some(app) => app.to_owned(),
            None => {
                // No app in front: the shell is the foreground and its own windows are the tree.
                main.extend(windows.iter().filter(|w| app_of(w).is_some_and(is_shell) && root_of(w).is_some() && kind_of(w) != "keyboard"));
                main.first().and_then(|w| app_of(w))?.to_owned()
            }
        },
        Some(front) => {
            // A view service in front is its host's screen: the host names it in a remote node.
            let host = candidates.iter().filter(|w| app_of(w) != Some(front)).find(|w| {
                let mut apps = Vec::new();
                root_of(w).iter().for_each(|r| remote_apps(r, &mut apps));
                apps.contains(&front)
            });
            let bundle = host.and_then(|w| app_of(w)).unwrap_or(front);
            let mut services = Vec::new();
            for w in candidates.iter().filter(|w| app_of(w) == Some(bundle)) {
                root_of(w).iter().for_each(|r| remote_apps(r, &mut services));
            }
            main.extend(candidates.iter().filter(|w| app_of(w) == Some(bundle) || app_of(w).is_some_and(|a| services.contains(&a))));
            bundle.to_owned()
        }
    };
    // The host's windows first, then its services', each app's alert windows after its others: the app's
    // own order (the runner takes the alerts out of the tree and appends them last).
    main.sort_by_key(|w| (app_of(w) != Some(bundle.as_str()), kind_of(w) == "alert"));
    Some((bundle, main))
}

/// The app whose screen it is, and the trees to read for it, in the order the runner's hierarchy has them.
fn trees<'a>(windows: &'a [Value], errors: &'a [Value]) -> Option<(String, Vec<Root<'a>>)> {
    let (bundle, main) = front_windows(windows, errors)?;
    let mut roots: Vec<Root<'_>> = main.iter().filter_map(|w| root_of(w)).map(|node| Root { node, prune: true }).collect();
    let mut modals: Vec<&Value> = Vec::new();
    for root in &roots {
        collect_modals(root.node, &mut modals);
    }
    if !is_shell(&bundle) {
        for w in windows.iter().filter(|w| app_of(w).is_some_and(is_shell) && kind_of(w) != "keyboard") {
            root_of(w).iter().for_each(|r| collect_modals(r, &mut modals));
        }
    }
    roots.extend(modals.into_iter().map(|node| Root { node, prune: false }));
    Some((bundle, roots))
}

/// The bundle id of the app in front in `observe`.
pub fn front_app(observe: &Value) -> Option<String> {
    let windows = observe.get("windows")?.as_array()?;
    let errors = observe.get("errors").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    trees(windows, errors).map(|(bundle, _)| bundle)
}

/// AutoMobile's identity of the screen `observe` (an iOS frame as JSON) shows; `None` without an
/// application window that has a tree or without any signal.
pub fn identity(observe: &Value) -> Option<ScreenIdentity> {
    let windows = observe.get("windows")?.as_array()?;
    let errors = observe.get("errors").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let (bundle, roots) = trees(windows, errors)?;
    let (modal_class, modal_title, presentation) = modal(&roots);
    let components = IdentityComponents {
        bundle_id: Some(bundle),
        navigation_route: None,
        navigation_title: navigation_title(&roots).map(str::to_owned),
        selected_tab: roots.iter().find_map(|r| selected_tab(r.node, Bars::default(), r.prune)).map(str::to_owned),
        modal_class,
        modal_title,
        presentation,
        focused_element_id: focused_element(&roots),
        keyboard_visible: keyboard::of_frame(observe).shown.then_some(true),
    };
    let c = &components;
    let high = c.modal_class.is_some() || c.navigation_title.is_some() || c.presentation.is_some();
    let medium = c.selected_tab.is_some() || c.focused_element_id.is_some() || c.keyboard_visible.is_some();
    if !(high || medium || c.modal_title.is_some()) {
        return None;
    }
    let confidence = if high {
        IdentityConfidence::High
    } else if medium {
        IdentityConfidence::Medium
    } else {
        IdentityConfidence::Low
    };
    Some(ScreenIdentity { platform: IdentityPlatform::Ios, source: IdentitySource::Heuristic, confidence, key: make_key(c), components })
}

#[cfg(test)]
#[path = "ios_identity_tests.rs"]
mod tests;
