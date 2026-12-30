//! Which notification look a watchOS runner hierarchy shows (#3792, ported from AutoMobile's
//! `WatchNotificationLook.ts`). Tapping or dismissing a notification depends on the look: a short
//! look has no control on screen, a long look has its actions, a compact banner puts the title
//! beside the icon, and the permission prompt has controls but no app icon.
//!
//! The hierarchy is the runner's `data` object read as JSON: `screenWidth`, `screenHeight` and a
//! `root` of nodes with `className` (`XCUIElementType(<n>)`), `accessibilityLabel`, `bounds`
//! (`left`, `top`, `right`, `bottom`) and `children`. Hidden, occluded and transparent subtrees
//! are skipped, as the runner's converter drops them.

use serde_json::Value;

const ALERT: u32 = 7;
const IMAGE: u32 = 43;
const STATIC_TEXT: u32 = 48;
/// Element types that activate on tap: buttons, cells, links, menu items, switches, keys and
/// text inputs.
const TAP: [u32; 23] = [9, 10, 12, 14, 15, 16, 17, 20, 27, 30, 40, 41, 42, 45, 49, 50, 52, 54, 56, 59, 60, 75, 80];

/// The look a system alert with content is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Content but no control on screen, the title under a large icon. The long look replaces it.
    ShortLook,
    /// The notification with its action buttons (or at least one control on screen).
    LongLook,
    /// A compact banner: the title beside the icon. A tap on it opens the long look.
    Banner,
    /// The notification permission prompt: controls on screen and no app icon.
    Prompt,
}

#[derive(Clone, Copy)]
struct Bounds {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

fn element_type(node: &Value) -> Option<u32> {
    let name = node.get("className")?.as_str()?;
    name.strip_prefix("XCUIElementType(")?.strip_suffix(')')?.parse().ok()
}

fn visible(node: &Value) -> bool {
    let flag = |key| node.get(key).and_then(Value::as_bool).unwrap_or(false);
    let alpha = node.get("alpha").and_then(Value::as_f64).unwrap_or(1.0);
    !flag("isHidden") && !flag("isOccluded") && alpha > 0.0
}

fn children(node: &Value) -> impl Iterator<Item = &Value> {
    node.get("children").and_then(Value::as_array).into_iter().flatten().filter(|child| visible(child))
}

fn bounds(node: &Value) -> Bounds {
    let side = |key| node.get("bounds").and_then(|b| b.get(key)).and_then(Value::as_f64).unwrap_or(0.0);
    Bounds { left: side("left"), top: side("top"), right: side("right"), bottom: side("bottom") }
}

fn labeled_text(node: &Value) -> bool {
    element_type(node) == Some(STATIC_TEXT) && node.get("accessibilityLabel").and_then(Value::as_str).is_some_and(|label| !label.is_empty())
}

fn is_tap(node: &Value) -> bool {
    element_type(node).is_some_and(|t| TAP.contains(&t))
}

/// Static text or a control: the status-bar alert (clock, icons) has neither.
fn is_content(node: &Value) -> bool {
    is_tap(node) || labeled_text(node)
}

fn alerts(node: &Value) -> Vec<&Value> {
    children(node).flat_map(|child| if element_type(child) == Some(ALERT) { vec![child] } else { alerts(child) }).collect()
}

fn root_alerts(hierarchy: &Value) -> Vec<&Value> {
    let Some(root) = hierarchy.get("root") else {
        return Vec::new();
    };
    if element_type(root) == Some(ALERT) { vec![root] } else { alerts(root) }
}

fn descendants(node: &Value) -> Vec<&Value> {
    children(node)
        .flat_map(|child| {
            let mut all = vec![child];
            all.extend(descendants(child));
            all
        })
        .collect()
}

fn on_screen(node: &Value, hierarchy: &Value) -> bool {
    let size = |key| hierarchy.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let b = bounds(node);
    b.right > b.left && b.bottom > b.top && b.right > 0.0 && b.bottom > 0.0 && b.left < size("screenWidth") && b.top < size("screenHeight")
}

/// A banner puts a labeled text right of an icon, level with it.
fn is_banner(nodes: &[&Value]) -> bool {
    let icons: Vec<Bounds> = nodes.iter().filter(|n| element_type(n) == Some(IMAGE)).map(|n| bounds(n)).collect();
    nodes.iter().filter(|n| labeled_text(n)).any(|text| {
        let t = bounds(text);
        icons.iter().any(|i| t.left >= i.right && t.top < i.bottom && t.bottom > i.top)
    })
}

/// Whether the runner reports a system alert with content: the permission prompt or a
/// notification look, not the status-bar alert that can accompany them.
pub fn system_alert(hierarchy: &Value) -> bool {
    root_alerts(hierarchy).into_iter().any(|alert| descendants(alert).into_iter().any(is_content))
}

fn classify(alert: &Value, hierarchy: &Value) -> Option<Look> {
    let nodes = descendants(alert);
    if !nodes.iter().any(|n| is_content(n)) {
        return None;
    }
    let control_on_screen = nodes.iter().any(|n| is_tap(n) && on_screen(n, hierarchy));
    let has_icon = nodes.iter().any(|n| element_type(n) == Some(IMAGE));
    Some(match (control_on_screen, has_icon) {
        (true, true) => Look::LongLook,
        (true, false) => Look::Prompt,
        (false, _) if is_banner(&nodes) => Look::Banner,
        (false, _) => Look::ShortLook,
    })
}

/// The look of the first system alert with content, or `None` when there is none.
pub fn look(hierarchy: &Value) -> Option<Look> {
    root_alerts(hierarchy).into_iter().find_map(|alert| classify(alert, hierarchy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(text: &str) -> Value {
        let mut value: Value = serde_json::from_str(text).expect("fixture");
        value["data"].take()
    }

    #[test]
    fn every_fixture_is_classified() {
        // AutoMobile's 26.5 "short look" capture is a compact banner: its title sits beside the icon.
        let cases = [
            ("notification-short-look-watchos27", Some(Look::ShortLook)),
            ("notification-short-look", Some(Look::Banner)),
            ("notification-banner-watchos27", Some(Look::Banner)),
            ("notification-long-look-watchos27", Some(Look::LongLook)),
            ("notification-long-look", Some(Look::LongLook)),
            ("notification-permission-alert", Some(Look::Prompt)),
            ("sdk-hierarchy-live", None),
        ];
        // Literal paths: ci-scope reads each include_str! to decide which jobs a change runs.
        let loaded = [
            fixture(include_str!("../testdata/watch-look/notification-short-look-watchos27.json")),
            fixture(include_str!("../testdata/watch-look/notification-short-look.json")),
            fixture(include_str!("../testdata/watch-look/notification-banner-watchos27.json")),
            fixture(include_str!("../testdata/watch-look/notification-long-look-watchos27.json")),
            fixture(include_str!("../testdata/watch-look/notification-long-look.json")),
            fixture(include_str!("../testdata/watch-look/notification-permission-alert.json")),
            fixture(include_str!("../testdata/watch-look/sdk-hierarchy-live.json")),
        ];
        for ((name, want), hierarchy) in cases.iter().zip(&loaded) {
            assert_eq!(look(hierarchy), *want, "{name}");
            assert_eq!(system_alert(hierarchy), want.is_some(), "{name}");
        }
    }

    #[test]
    fn dismissed_reply_has_no_alert() {
        let reply: Value =
            serde_json::from_str(include_str!("../testdata/watch-look/notification-dismissed-app-not-foreground.json")).expect("fixture");
        assert_eq!(look(&reply), None);
        assert!(!system_alert(&reply));
    }

    #[test]
    fn hidden_alert_is_ignored() {
        let mut hierarchy = fixture(include_str!("../testdata/watch-look/notification-long-look.json"));
        assert!(system_alert(&hierarchy));
        let alert = &mut hierarchy["root"]["children"];
        // Hide every top-level child: no alert remains.
        for child in alert.as_array_mut().expect("fixture") {
            child["isHidden"] = Value::Bool(true);
        }
        assert_eq!(look(&hierarchy), None);
    }
}
