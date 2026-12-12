//! The launcher's "Add to home screen" pin dialog in an observe tree (#3642, part of #2530).
//!
//! A saved prototype is pinned through the launcher, which asks before it adds the shortcut. The
//! finder answers from one tree: where to tap to accept, that the dialog is there but its accept
//! label is unknown, or that there is no dialog. It matches labels (OEM launchers' resource ids
//! aren't captured) and never selects a cancel control. The API 37 Pixel Launcher dialog is
//! Compose, so its "Cancel" and "Add to home screen" are plain text with no click action (the
//! handler sits on an unreported ancestor): any labeled node with bounds qualifies, and a node with
//! a click action is preferred over one without.

use sim_a11y::A11yNode;

/// Labels that only ever name the launcher's accept control (Pixel Launcher and Launcher3 text).
const UNAMBIGUOUS_ACCEPT: [&str; 2] = ["add to home screen", "add automatically"];
/// A bare "Add" is accepted only beside a cancel label, where it is clearly a dialog button.
const BARE_ACCEPT: &str = "add";
const CANCEL_LABELS: [&str; 4] = ["cancel", "don't add", "dont add", "no thanks"];

/// What the tree shows of the pin dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinDialog {
    /// The accept button: its label as shown and the pixel to tap.
    Found { label: String, x: i32, y: i32 },
    /// A cancel label but no accept: the labels on screen, in tree order.
    Unrecognized { visible_buttons: Vec<String> },
    /// No dialog.
    Absent,
}

/// Finds the pin dialog's accept button in `root`.
pub fn find(root: &A11yNode) -> PinDialog {
    let mut labeled = Vec::new();
    collect(root, &mut labeled);
    let has_cancel = labeled.iter().any(|n| CANCEL_LABELS.contains(&n.lower.as_str()));
    let is_accept = |n: &Labeled| UNAMBIGUOUS_ACCEPT.contains(&n.lower.as_str()) || (has_cancel && n.lower == BARE_ACCEPT);
    let accept = labeled.iter().find(|n| is_accept(n) && n.actionable).or_else(|| labeled.iter().find(|n| is_accept(n)));
    if let Some(n) = accept {
        let (x, y) = n.node.bounds.map_or((0, 0), |b| (mid(b.x, b.width), mid(b.y, b.height)));
        return PinDialog::Found { label: n.label.to_string(), x, y };
    }
    if has_cancel {
        return PinDialog::Unrecognized { visible_buttons: labeled.iter().map(|n| n.label.to_string()).collect() };
    }
    PinDialog::Absent
}

/// The middle of a span, a half pixel rounded up as the tap point (`Bounds::center` rounds down).
fn mid(start: i32, len: i32) -> i32 {
    start + (len + 1) / 2
}

struct Labeled<'a> {
    node: &'a A11yNode,
    label: &'a str,
    lower: String,
    actionable: bool,
}

fn collect<'a>(node: &'a A11yNode, out: &mut Vec<Labeled<'a>>) {
    let label = node.label.as_deref().map(str::trim).unwrap_or_default();
    if node.bounds.is_some() && !label.is_empty() {
        out.push(Labeled { node, label, lower: label.to_lowercase(), actionable: node.actions.iter().any(|a| a == "click") });
    }
    for child in &node.children {
        collect(child, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_a11y::uiautomator;

    // Captured by AutoMobile (test/fixtures/android-pin-dialog/, at 70ee1eb20e); see
    // testdata/pin_dialog/provenance.jsonc.
    const API37: &str = include_str!("../testdata/pin_dialog/pin-dialog-api37-issue12261-uiautomator.xml");
    const API37_FIRST: &str = include_str!("../testdata/pin_dialog/pin-dialog-api37-uiautomator.xml");
    const API33: &str = include_str!("../testdata/pin_dialog/pin-dialog-api33-uiautomator.xml");
    const API30: &str = include_str!("../testdata/pin_dialog/pin-dialog-api30-launcher3-uiautomator.xml");
    const HOME: &str = include_str!("../testdata/pin_dialog/api34-page2-uiautomator.xml");

    fn tree(xml: &str) -> A11yNode {
        uiautomator::parse(xml).expect("captured dump parses")
    }

    fn found(label: &str, x: i32, y: i32) -> PinDialog {
        PinDialog::Found { label: label.into(), x, y }
    }

    /// The tree reduced to the nodes whose label is `want`, case-insensitively.
    fn only(root: &A11yNode, want: &str) -> A11yNode {
        let mut all = Vec::new();
        collect(root, &mut all);
        let mut out = A11yNode::new(root.role);
        out.children = all.iter().filter(|n| n.lower == want).map(|n| n.node.without_children()).collect();
        out
    }

    #[test]
    fn captured_dialogs_give_the_accept_button() {
        assert_eq!(find(&tree(API37)), found("Add to home screen", 783, 2233));
        assert_eq!(find(&tree(API33)), found("Add to home screen", 831, 2253));
        assert_eq!(find(&tree(API30)), found("ADD AUTOMATICALLY", 746, 1529));
    }

    #[test]
    fn the_first_api_37_capture_has_a_compose_accept_without_click() {
        let PinDialog::Found { label, .. } = find(&tree(API37_FIRST)) else { panic!("no accept found") };
        assert_eq!(label, "Add to home screen");
    }

    #[test]
    fn cancel_alone_is_unrecognized_with_its_label() {
        assert_eq!(find(&only(&tree(API37), "cancel")), PinDialog::Unrecognized { visible_buttons: vec!["Cancel".into()] });
        assert_eq!(find(&only(&tree(API33), "cancel")), PinDialog::Unrecognized { visible_buttons: vec!["Cancel".into()] });
        assert_eq!(find(&only(&tree(API30), "cancel")), PinDialog::Unrecognized { visible_buttons: vec!["CANCEL".into()] });
    }

    #[test]
    fn a_launcher_home_page_has_no_dialog() {
        assert_eq!(find(&tree(HOME)), PinDialog::Absent);
    }

    #[test]
    fn a_bare_add_needs_a_cancel_beside_it() {
        let xml = |nodes: &str| format!(r#"<hierarchy rotation="0">{nodes}</hierarchy>"#);
        let add = r#"<node text="Add" bounds="[0,0][100,50]" clickable="true" class="android.widget.Button"/>"#;
        let cancel = r#"<node text="Cancel" bounds="[100,0][200,50]" clickable="true" class="android.widget.Button"/>"#;
        assert_eq!(find(&tree(&xml(add))), PinDialog::Absent);
        assert_eq!(find(&tree(&xml(&format!("{add}{cancel}")))), found("Add", 50, 25));
        assert_eq!(find(&tree(&xml(cancel))), PinDialog::Unrecognized { visible_buttons: vec!["Cancel".into()] });
    }

    #[test]
    fn a_clickable_match_beats_an_earlier_inert_one() {
        let xml = r#"<hierarchy rotation="0">
            <node text="Add to home screen" bounds="[0,0][100,50]" clickable="false" class="android.widget.TextView"/>
            <node text="add to home screen" bounds="[0,100][100,150]" clickable="true" class="android.widget.Button"/>
            <node text="Cancel" bounds="[0,200][100,250]" clickable="true" class="android.widget.Button"/>
        </hierarchy>"#;
        assert_eq!(find(&tree(xml)), found("add to home screen", 50, 125));
    }
}
