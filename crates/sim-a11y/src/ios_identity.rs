//! An iOS frame's screen identity (#4569): AutoMobile's `deriveIosScreenIdentity`
//! (`src/features/observe/ios/IosScreenIdentity.ts`), read off the tree the frame already has, with
//! no read of the device. It is a different derivation from Android's pane title (iOS trees have
//! none): the navigation bar's title, the selected tab, an alert, sheet or popover, the focused
//! element and the keyboard, each a signal of the screen, keyed together.
//!
//! The reference's rules, which this follows (line numbers are of `IosScreenIdentity.ts`):
//!
//! - **Navigation title** (`findNavigationTitle`, 138-167): the first descendant, in pre-order, of a
//!   navigation bar (`UINavigationBar`, `XCUIElementTypeNavigationBar`) that is a
//!   `_UINavigationBarTitleControl`, `UILabel` or static text and has text; else the text of the
//!   last navigation bar that has any.
//! - **Selected tab** (`findSelectedTab`, 173-200): the first selected node that has the `tab` role
//!   or is a button (`UITabBarButton`, `UIButton`, a button element) inside a tab bar (`UITabBar`,
//!   `XCUIElementTypeTabBar`): its text, else its identifier.
//! - **Modal** (`findModal`, 202-223): the first node of class `UIActionSheet`, `UIAlertController`,
//!   `UIAlertView`, `UIPopoverPresentationController`, `XCUIElementTypeAlert` or
//!   `XCUIElementTypeSheet`: its class and the first text at or under it. Else a popover
//!   (`findPopover`, 225-255): the node whose children include `PopoverDismissRegion`, with the
//!   first label or static text among that node's other children, as `presentation: "popover"`.
//! - **Focused element** (`findFocusedElementId`, 257-271): the first focused node's identifier,
//!   else its text, else its class.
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
//! How a simee node answers AutoMobile's attributes. A class matches when `native.base_class` or
//! `native.class` is the UIKit name, or, for the `XCUIElementType` names, when `native.automation_type`
//! is that element type's number (`xcui`). The text of a node is its label, trimmed (an empty one is
//! none), as the reference's `text`; its resource id is the node's `identifier`. The tree read is the
//! foreground app window's (the focused, else the active, else the topmost application window,
//! [`screen::foreground_app`]): one hierarchy, as the reference reads the app's, so a system alert
//! of another process (SpringBoard's location prompt) is not part of it, as it isn't of the app's tree.
//!
//! Pure, no I/O; reads the frame as JSON, as `wire::stamp_screen_identity` stamps it.

use serde_json::Value;

use crate::keyboard;
use crate::screen::{self, IdentityComponents, IdentityConfidence, IdentityPlatform, IdentitySource, ScreenIdentity};

/// `XCUIElementType` raw values the reference's class names stand for.
mod xcui {
    pub const SHEET: i64 = 5;
    pub const ALERT: i64 = 7;
    pub const BUTTON: i64 = 9;
    pub const NAVIGATION_BAR: i64 = 21;
    pub const TAB_BAR: i64 = 22;
    pub const STATIC_TEXT: i64 = 48;
}

const MODAL_CLASSES: [&str; 6] = [
    "UIActionSheet",
    "UIAlertController",
    "UIAlertView",
    "UIPopoverPresentationController",
    "XCUIElementTypeAlert",
    "XCUIElementTypeSheet",
];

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

/// The class a node reports as AutoMobile's `class`: the UIKit base class, else the class.
fn class_of(n: &Value) -> Option<&str> {
    native_str(n, "base_class").or_else(|| native_str(n, "class")).filter(|c| !c.is_empty())
}

/// `visit` over `n` and its descendants in pre-order, stopping when it answers `Some`.
fn find<'a, T>(n: &'a Value, visit: &mut impl FnMut(&'a Value) -> Option<T>) -> Option<T> {
    visit(n).or_else(|| children(n).iter().find_map(|c| find(c, visit)))
}

fn navigation_title(root: &Value) -> Option<&str> {
    let mut fallback = None;
    let mut found = None;
    find::<()>(root, &mut |bar| {
        if found.is_some() || !is_class(bar, &["UINavigationBar"], Some(xcui::NAVIGATION_BAR)) {
            return None;
        }
        fallback = text(bar).or(fallback);
        found = find(bar, &mut |d| {
            if is_class(d, &["_UINavigationBarTitleControl", "UILabel"], Some(xcui::STATIC_TEXT)) { text(d) } else { None }
        });
        None
    });
    found.or(fallback)
}

fn selected_tab(n: &Value, in_tab_bar: bool) -> Option<&str> {
    let in_bar = in_tab_bar || is_class(n, &["UITabBar"], Some(xcui::TAB_BAR));
    if n.get("selected").and_then(Value::as_bool) == Some(true) {
        let by_role = n.get("role").and_then(Value::as_str) == Some("tab");
        let by_bar = in_bar && is_class(n, &["UITabBarButton", "UIButton"], Some(xcui::BUTTON));
        if by_role || by_bar {
            return text(n).or_else(|| text_member(n, "identifier"));
        }
    }
    children(n).iter().find_map(|c| selected_tab(c, in_bar))
}

/// The class AutoMobile reports for an alert or sheet node, `None` when it is neither.
fn modal_class(n: &Value) -> Option<String> {
    if let Some(c) = MODAL_CLASSES.iter().find(|c| is_class(n, &[*c], None)) {
        return Some((*c).to_owned());
    }
    match automation_type(n) {
        Some(xcui::ALERT) => Some("XCUIElementTypeAlert".to_owned()),
        Some(xcui::SHEET) => Some("XCUIElementTypeSheet".to_owned()),
        _ => None,
    }
}

/// `(modal_class, modal_title, presentation)`.
type Modal = (Option<String>, Option<String>, Option<String>);

fn modal(root: &Value) -> Modal {
    if let Some((node, class)) = find(root, &mut |n| modal_class(n).map(|c| (n, c))) {
        return (Some(class), find(node, &mut |n| text(n)).map(str::to_owned), None);
    }
    // A popover: the node whose children include the dismiss region.
    let siblings = find(root, &mut |n| {
        let kids = children(n);
        let region = kids.iter().position(|c| c.get("identifier").and_then(Value::as_str) == Some("PopoverDismissRegion"))?;
        Some(kids.iter().enumerate().filter(|(i, _)| *i != region).map(|(_, c)| c).collect::<Vec<_>>())
    });
    let Some(siblings) = siblings else { return (None, None, None) };
    // The first label with text, the siblings in order, each pre-order.
    let title =
        siblings.iter().find_map(|s| find(s, &mut |n| if is_class(n, &["UILabel"], Some(xcui::STATIC_TEXT)) { text(n) } else { None }));
    (None, title.map(str::to_owned), Some("popover".to_owned()))
}

fn focused_element(root: &Value) -> Option<String> {
    let n = find(root, &mut |n| (n.get("focused").and_then(Value::as_bool) == Some(true)).then_some(n))?;
    text_member(n, "identifier").or_else(|| text(n)).or_else(|| class_of(n)).map(str::to_owned)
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

/// AutoMobile's identity of the screen `observe` (an iOS frame as JSON) shows; `None` without an
/// application window that has a tree or without any signal.
pub fn identity(observe: &Value) -> Option<ScreenIdentity> {
    let windows = observe.get("windows")?.as_array()?;
    let refs = crate::wire::json_window_refs(windows);
    let window = &windows[screen::foreground_app(None, &refs)?];
    let root = window.get("root").filter(|r| !r.is_null())?;
    let (modal_class, modal_title, presentation) = modal(root);
    let components = IdentityComponents {
        bundle_id: window.get("app").and_then(Value::as_str).map(str::to_owned),
        navigation_title: navigation_title(root).map(str::to_owned),
        selected_tab: selected_tab(root, false).map(str::to_owned),
        modal_class,
        modal_title,
        presentation,
        focused_element_id: focused_element(root),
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
