//! `uiautomator dump` (UiAutomation) as an accessibility tree.
//!
//! The dump is one `<node>` per accessibility node with `text`, `content-desc`, `class`,
//! `resource-id`, `bounds` (`[left,top][right,bottom]`, in the screen's pixels as it is turned) and
//! boolean flags; API 34 and later add `hint`, `drawing-order` and `display-id`. It has no heading
//! flag, state description, pane title or accessibility focus, so `heading` is null here and
//! `docs/research/a11y-tree.md` records what that costs.

use serde_json::json;

use super::{A11yNode, Bounds, Role, finish};

/// The tree in `xml`: a synthetic `application` root over the dump's window roots.
///
/// `uiautomator dump /dev/tty` appends a status line after `</hierarchy>`, which is ignored.
pub fn parse(xml: &str) -> Result<A11yNode, String> {
    let start = xml.find("<hierarchy").ok_or("the dump has no <hierarchy>: uiautomator printed something else")?;
    let body = &xml[start..];
    let end = body.find("</hierarchy>").map_or(body.len(), |i| i + "</hierarchy>".len());
    let doc = roxmltree::Document::parse(&body[..end]).map_err(|e| format!("the uiautomator dump isn't well-formed XML: {e}"))?;
    let hierarchy = doc.root_element();
    let mut root = A11yNode::new(Role::Application);
    if let Some(rotation) = hierarchy.attribute("rotation") {
        root.native.insert("rotation".into(), json!(rotation));
    }
    root.children = hierarchy.children().filter(|n| n.has_tag_name("node")).map(convert).collect();
    root.bounds = union(&root.children);
    // The windows' package says what the screen shows.
    if let Some(package) = root.children.last().and_then(|c| c.native.get("package")).cloned() {
        root.native.insert("package".into(), package);
    }
    finish(&mut root, true);
    Ok(root)
}

/// The box around every child's box; `None` when none has one.
pub(crate) fn union(children: &[A11yNode]) -> Option<Bounds> {
    let boxes: Vec<Bounds> = children.iter().filter_map(|c| c.bounds).collect();
    let left = boxes.iter().map(|b| b.x).min()?;
    let top = boxes.iter().map(|b| b.y).min()?;
    let right = boxes.iter().map(|b| b.x + b.width).max()?;
    let bottom = boxes.iter().map(|b| b.y + b.height).max()?;
    Some(Bounds::from_corners(left, top, right, bottom))
}

/// `[l,t][r,b]`.
pub fn parse_bounds(text: &str) -> Option<Bounds> {
    let nums: Vec<i32> = text.split(['[', ']', ',']).filter(|s| !s.is_empty()).map(|s| s.trim().parse().ok()).collect::<Option<_>>()?;
    match nums[..] {
        [l, t, r, b] => Some(Bounds::from_corners(l, t, r, b)),
        _ => None,
    }
}

fn convert(n: roxmltree::Node) -> A11yNode {
    let flag = |name: &str| n.attribute(name).map(|v| v == "true");
    let text = |name: &str| n.attribute(name).filter(|v| !v.is_empty()).map(str::to_string);
    let class = n.attribute("class").unwrap_or_default();
    let children: Vec<A11yNode> = n.children().filter(|c| c.has_tag_name("node")).map(convert).collect();
    let clickable = flag("clickable") == Some(true);
    let role = role_for_class(class, clickable, !children.is_empty());
    let mut node = A11yNode::new(role);
    let password = flag("password") == Some(true);
    let (content_desc, shown) = (text("content-desc"), text("text").map(|t| if password { mask_password(&t) } else { t }));
    // A field's text is what was typed into it; everywhere else it is the label.
    if role == Role::TextField {
        node.label = content_desc;
        node.value = shown;
    } else {
        node.label = content_desc.or(shown);
    }
    node.hint = text("hint");
    node.identifier = text("resource-id");
    node.bounds = n.attribute("bounds").and_then(parse_bounds);
    node.enabled = flag("enabled");
    node.focusable = flag("focusable");
    node.focused = flag("focused");
    node.selected = flag("selected");
    if flag("checkable") == Some(true) {
        node.checked = flag("checked");
    }
    if clickable {
        node.actions.push("click".into());
    }
    if flag("long-clickable") == Some(true) {
        node.actions.push("long_click".into());
    }
    if flag("scrollable") == Some(true) {
        node.actions.push("scroll".into());
    }
    for key in ["class", "package", "resource-id", "drawing-order", "display-id"] {
        if let Some(v) = text(key) {
            node.native.insert(key.into(), json!(v));
        }
    }
    for key in ["NAF", "password"] {
        if flag(key) == Some(true) {
            node.native.insert(key.into(), json!(true));
        }
    }
    node.children = children;
    node
}

/// A password field's text as CtrlProxy gives it (`ViewHierarchyExtractor.kt`): one `•` per UTF-16
/// unit, so the length shows and the text never does. The framework's own text for such a field
/// is the transformed one (bullets, the last typed character shown for a moment), which this
/// makes the same however the device is set.
pub fn mask_password(text: &str) -> String {
    "•".repeat(text.encode_utf16().count())
}

/// The role a widget class stands for. A bare `View` that can be clicked and holds nothing is
/// how Compose draws a button.
pub fn role_for_class(class: &str, clickable: bool, has_children: bool) -> Role {
    let name = class.rsplit(['.', '$']).next().unwrap_or(class);
    let has = |s: &str| name.contains(s);
    if has("RadioButton") {
        Role::Radio
    } else if has("CheckBox") || has("Checkbox") {
        Role::Checkbox
    } else if has("Switch") || has("ToggleButton") {
        Role::Switch
    } else if has("EditText") || has("AutoCompleteTextView") || name == "TextInputEditText" {
        Role::TextField
    } else if has("Button") || has("FloatingActionButton") || has("Chip") {
        Role::Button
    } else if has("SeekBar") || name.ends_with("Slider") {
        Role::Slider
    } else if has("ImageView") {
        Role::Image
    } else if has("TextView") || name == "Text" {
        Role::Text
    } else if has("WebView") {
        Role::Web
    } else if has("RecyclerView") || has("ListView") || has("GridView") {
        Role::List
    } else if has("ScrollView") || has("ViewPager") {
        Role::ScrollView
    } else if has("Tab") && !has("Table") {
        Role::Tab
    } else if clickable && !has_children {
        Role::Button
    } else if name.ends_with("Layout") || name.ends_with("ViewGroup") || name == "View" || has_children {
        Role::Group
    } else {
        Role::Other
    }
}
