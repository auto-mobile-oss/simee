//! The State panel (#3849): a read-only tree of the desktop's own state: selection, panes,
//! settings and the device on stage. It is read from [`State`] each frame the host is open, never
//! changed, and redacted ([`sim_core::devtools_actions::redact_tree`]) before anything shows or
//! publishes it. A folded node is the panel's only state.

use std::collections::BTreeSet;

use rune::tok::{Theme, type_};
use rune::{El, ScrollSpec, col, row, text};
use serde_json::{Value, json};
use sim_core::devtools_actions::redact_tree;

use super::chip;
use crate::State;

/// The tree as the host last published it: the API's copy, written by the publisher thread,
/// which has no window to read. Set while the host is open.
pub static PUBLISHED: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

/// What the State panel remembers: the paths of the nodes folded shut.
#[derive(Default)]
pub struct Ui {
    pub folded: BTreeSet<String>,
}

/// The tree: what the desktop shows now, redacted.
pub fn tree(s: &State) -> Value {
    let settings = serde_json::to_value(&s.prefs.current).unwrap_or(Value::Null);
    redact_tree(&json!({
        "selection": {
            "selected": s.selected,
            "devices": s.devices.len(),
            "status": s.status,
            "busy": s.window_busy,
            "scan_error": s.scan_error,
        },
        "panes": {
            "sidebar": format!("{:?}", crate::sidebar::selected(s)),
            "devtools": {"open": s.devtools.open, "panel": s.prefs.current.devtools.panel, "dock": s.prefs.current.devtools.dock},
        },
        "device": {
            "ios_live": s.live.as_ref().map(|l| l.udid.clone()),
            "android_screen": s.screen.is_some(),
            "offline": s.offline,
            "dark": s.dark,
            "visible": s.visible,
            "focused": s.focused,
        },
        "queue": {"actions": s.actions.len(), "inputs": s.inputs.len()},
        "settings": settings,
    }))
}

/// The State panel's snapshot as the window shows it.
pub fn snapshot(s: &State) -> Value {
    json!({"panel": "state", "version": sim_core::devtools::SNAPSHOT_VERSION, "tree": tree(s)})
}

/// One line of the outline: its depth, key, path, a scalar's text or a container's size.
struct Line {
    depth: usize,
    key: String,
    path: String,
    value: Option<String>,
    size: Option<usize>,
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    }
}

fn flatten(key: &str, path: &str, v: &Value, depth: usize, folded: &BTreeSet<String>, out: &mut Vec<Line>) {
    let children: Vec<(String, &Value)> = match v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        _ => Vec::new(),
    };
    let container = matches!(v, Value::Object(_) | Value::Array(_));
    out.push(Line {
        depth,
        key: key.to_owned(),
        path: path.to_owned(),
        value: (!container).then(|| scalar(v)),
        size: container.then_some(children.len()),
    });
    if container && !folded.contains(path) {
        for (k, c) in children {
            flatten(&k, &format!("{path}/{k}"), c, depth + 1, folded, out);
        }
    }
}

fn fold(s: &mut State, path: &str) {
    let folded = &mut s.devtools.state.folded;
    if !folded.remove(path) {
        folded.insert(path.to_owned());
    }
}

fn fold_all(s: &mut State) {
    let tree = tree(s);
    let mut all = Vec::new();
    flatten("state", "", &tree, 0, &BTreeSet::new(), &mut all);
    s.devtools.state.folded = all.into_iter().filter(|l| l.size.is_some() && l.depth > 0).map(|l| l.path).collect();
}

fn unfold_all(s: &mut State) {
    s.devtools.state.folded.clear();
}

pub fn view(s: &State, t: Theme) -> El {
    let tree = tree(s);
    let mut lines = Vec::new();
    flatten("state", "", &tree, 0, &s.devtools.state.folded, &mut lines);
    let mut list = col().key("devtools-state-tree").w_full().gap(1.0).px(8.0);
    for (i, l) in lines.iter().enumerate() {
        let indent = row().w(l.depth as f32 * 14.0).h(1.0);
        let mut line = row().key(format!("devtools-state-{i}")).w_full().gap(6.0).center_y().child(indent);
        match (&l.value, l.size) {
            (Some(v), _) => {
                line = line
                    .role("row")
                    .label(format!("{}: {v}", l.key))
                    .child(text(format!("{}:", l.key)).font(type_::MONO_CAPTION).color(t.text_secondary))
                    .child(text(v.clone()).font(type_::MONO_CAPTION).color(t.text).truncate().grow(1.0).min_w(0.0));
            }
            (None, size) => {
                let folded = s.devtools.state.folded.contains(&l.path);
                let path = l.path.clone();
                line = line
                    .role("button")
                    .label(format!("{}, {} items, {}", l.key, size.unwrap_or(0), if folded { "folded" } else { "open" }))
                    .checked(!folded)
                    .hover(t.hover)
                    .on_press(move |s: &mut State| fold(s, &path))
                    .child(text(if folded { "▸" } else { "▾" }).font(type_::MONO_CAPTION).color(t.text_secondary))
                    .child(text(l.key.clone()).font(type_::MONO_CAPTION).color(t.text))
                    .child(text(format!("({})", size.unwrap_or(0))).font(type_::MONO_CAPTION).color(t.text_secondary));
            }
        }
        list = list.child(line);
    }
    let bar = row()
        .key("devtools-state-bar")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .child(text("Read only: the desktop's state as it is now").font(type_::LABEL).color(t.text_secondary).grow(1.0))
        .child(chip("devtools-state-fold", "Fold all", "Fold every node under the root", None, t, fold_all))
        .child(chip("devtools-state-unfold", "Unfold all", "Open every node", None, t, unfold_all));
    col()
        .key("devtools-state")
        .w_full()
        .gap(4.0)
        .child(bar)
        .child(list.scroll(ScrollSpec { stick_bottom: false }).w_full().grow(1.0).min_h(0.0))
}
