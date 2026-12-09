//! `act` on iOS nodes (#2429): the node actions iOS runs, checked here so the accessibility helper
//! (`crates/sim-coresim/native/axserver.m`, "Acting") only resolves and performs.
//!
//! - [`IosAct`]: one action on one node, addressed as observe addresses it (a window id and a node
//!   key), with `expect` checked as Android's `act` checks it. Its names are Android's where iOS
//!   has the same action ([`ACTIONS`]), so one caller drives both platforms; `activate_link` and
//!   `custom:<name>` are iOS's own.
//! - [`Plan`]: how the action runs: an accessibility action by UIKit's number ([`Plan::Ax`]), a
//!   custom action by its name ([`Plan::Custom`]), a long press through simee's HID input at the
//!   node's center ([`Plan::Hold`]: UIKit has no accessibility long press), or a link to activate
//!   under the node ([`Plan::Link`]).
//! - [`request`] is the helper's `act` request for one element, and [`parse_acted`] its answer.
//! - [`link_target`] is the link `activate_link` activates: the node itself when it is a link, else
//!   the `occurrence`-th link under it whose label is `text` (case ignored), as AutoMobile's
//!   `request_activate_accessibility_link` picks one.
//!
//! The action numbers are UIKit's (UIAccessibility's `_iosAccessibilityPerformAction:withValue:`,
//! read from iOS 26.5's and checked on 26.5 and 27.2): only the ones listed here are ever sent;
//! others can crash the app that receives them (2014, scroll to a point, aborts SpringBoard when
//! its value isn't a point).

use serde_json::{Map, Value, json};

use super::A11yNode;
use super::Role;

/// UIKit's accessibility action numbers this module sends.
pub mod ax {
    pub const SCROLL_TO_VISIBLE: i32 = 2003;
    pub const INCREMENT: i32 = 2004;
    pub const DECREMENT: i32 = 2005;
    /// A page toward the content's end (VoiceOver's three-finger swipe up).
    pub const PAGE_DOWN: i32 = 2006;
    pub const PAGE_UP: i32 = 2007;
    pub const PAGE_RIGHT: i32 = 2008;
    pub const PAGE_LEFT: i32 = 2009;
    /// `accessibilityActivate`.
    pub const ACTIVATE: i32 = 2010;
    /// `accessibilityPerformEscape`.
    pub const ESCAPE: i32 = 2013;
    /// The element takes native focus (a text field becomes first responder).
    pub const NATIVE_FOCUS: i32 = 2044;
}

/// How long `long_click` holds, and the longest `press_and_hold`'s `duration_ms` may ask.
pub const HOLD_MS: u64 = 1000;
pub const MAX_HOLD_MS: u64 = 10_000;

/// How an action runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// An accessibility action by UIKit's number.
    Ax(i32),
    /// A custom action by its name, as the element lists it.
    Custom(String),
    /// A press held this long at the node's center, through simee's HID input.
    Hold(u64),
    /// The link under the node to activate ([`link_target`]).
    Link { text: Option<String>, occurrence: usize },
}

/// The node actions iOS runs, by name, and the accessibility action each one is (`None`: its
/// plan takes arguments, [`IosAct::parse`]). `click` on a link opens it, as a tap would.
pub const ACTIONS: &[(&str, Option<i32>)] = &[
    ("click", Some(ax::ACTIVATE)),
    ("long_click", None),
    ("press_and_hold", None),
    ("increment", Some(ax::INCREMENT)),
    ("decrement", Some(ax::DECREMENT)),
    ("show_on_screen", Some(ax::SCROLL_TO_VISIBLE)),
    ("scroll_forward", Some(ax::PAGE_DOWN)),
    ("scroll_backward", Some(ax::PAGE_UP)),
    ("scroll_down", Some(ax::PAGE_DOWN)),
    ("scroll_up", Some(ax::PAGE_UP)),
    ("scroll_right", Some(ax::PAGE_RIGHT)),
    ("scroll_left", Some(ax::PAGE_LEFT)),
    ("page_down", Some(ax::PAGE_DOWN)),
    ("page_up", Some(ax::PAGE_UP)),
    ("page_right", Some(ax::PAGE_RIGHT)),
    ("page_left", Some(ax::PAGE_LEFT)),
    ("dismiss", Some(ax::ESCAPE)),
    ("focus", Some(ax::NATIVE_FOCUS)),
    ("activate_link", None),
];

/// The names [`ACTIONS`] lists, for errors and help.
pub fn names() -> String {
    ACTIONS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
}

/// One node action on iOS, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct IosAct {
    pub window: i64,
    pub key: String,
    /// The action as asked.
    pub action: String,
    pub plan: Plan,
    /// What the node must still show ([`super::act::EXPECT_FIELDS`]), as Android's `act` takes it.
    pub expect: Option<Map<String, Value>>,
}

impl IosAct {
    /// `act`'s parameters (`window`, `key`, `action`, `args?`, `expect?`) for an iOS node action.
    pub fn parse(p: &Value) -> Result<IosAct, String> {
        let window = p.get("window").and_then(Value::as_i64).ok_or("`window` must be a window's `id` from observe or watch")?;
        let key = p.get("key").and_then(Value::as_str).ok_or("`key` must be a node's `key` from observe or watch")?;
        let action = p.get("action").and_then(Value::as_str).ok_or("`action` must be a string")?;
        let args = match p.get("args") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err("`args` must be an object".into()),
        };
        // `expect` and the key are checked as Android's `act` checks them.
        let expect = super::act::Act::new(window, key, "click", &Value::Null)?.expecting(p.get("expect").unwrap_or(&Value::Null))?.expect;
        let takes = |names: &[&str]| -> Result<(), String> {
            match args.keys().find(|k| !names.contains(&k.as_str())) {
                Some(extra) => {
                    let list = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
                    Err(format!("`{action}` takes no argument `{extra}` on iOS (its arguments: {list})"))
                }
                None => Ok(()),
            }
        };
        let plan = if let Some(name) = action.strip_prefix("custom:") {
            if name.is_empty() {
                return Err("`custom:` needs the action's name, as the element lists it (`custom:Edit mode`)".into());
            }
            takes(&[])?;
            Plan::Custom(name.to_owned())
        } else {
            match action {
                "long_click" => {
                    takes(&[])?;
                    Plan::Hold(HOLD_MS)
                }
                "press_and_hold" => {
                    takes(&["duration_ms"])?;
                    let ms = match args.get("duration_ms") {
                        None | Some(Value::Null) => HOLD_MS,
                        Some(v) => v
                            .as_u64()
                            .filter(|ms| (1..=MAX_HOLD_MS).contains(ms))
                            .ok_or_else(|| format!("`press_and_hold`'s `args.duration_ms` must be 1 to {MAX_HOLD_MS}"))?,
                    };
                    Plan::Hold(ms)
                }
                "activate_link" => {
                    takes(&["text", "occurrence"])?;
                    let text = match args.get("text") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(t)) if !t.trim().is_empty() => Some(t.clone()),
                        Some(_) => return Err("`activate_link`'s `args.text` must be the link's text, not blank".into()),
                    };
                    let occurrence = match args.get("occurrence") {
                        None | Some(Value::Null) => 0,
                        Some(v) => v
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or("`activate_link`'s `args.occurrence` must be a whole number from 0")?,
                    };
                    if text.is_none() && occurrence != 0 {
                        return Err("`activate_link`'s `args.occurrence` needs `args.text`".into());
                    }
                    Plan::Link { text, occurrence }
                }
                _ => match ACTIONS.iter().find(|(n, _)| *n == action) {
                    Some((_, Some(n))) => {
                        takes(&[])?;
                        Plan::Ax(*n)
                    }
                    _ => {
                        return Err(format!(
                            "`{action}` isn't an iOS node action: one of {}, custom:<name>, or set_text, append_text, clear_text",
                            names()
                        ));
                    }
                },
            }
        };
        Ok(IosAct { window, key: key.to_owned(), action: action.to_owned(), plan, expect })
    }

    /// Whether `node` still shows what `expect` names; the first field that differs when not.
    pub fn mismatch(&self, node: &A11yNode) -> Option<&str> {
        let expect = self.expect.as_ref()?;
        expect.iter().find_map(|(name, want)| {
            let have = match name.as_str() {
                "label" => node.label.as_deref(),
                "value" => node.value.as_deref(),
                "identifier" => node.identifier.as_deref(),
                _ => return Some(name.as_str()),
            };
            (have != want.as_str()).then_some(name.as_str())
        })
    }

    /// Whether the node lists the action (`offered`): its `actions` name it, a node with a link
    /// offers `activate_link`, a list or scroll view the scroll actions, every node
    /// `show_on_screen`, and a text field `focus`. A custom action's answer comes from the element
    /// ([`Acted::offered`]).
    pub fn offered(&self, node: &A11yNode) -> bool {
        match (&self.plan, self.action.as_str()) {
            (Plan::Link { .. }, _) => link_target(node, None, 0).is_some(),
            (_, "show_on_screen") => true,
            (_, "focus") => node.role == Role::TextField,
            (Plan::Hold(_), _) => node.actions.iter().any(|a| a == "click"),
            (_, "scroll_forward" | "scroll_backward" | "scroll_down" | "scroll_up" | "scroll_left" | "scroll_right")
            | (_, "page_down" | "page_up" | "page_left" | "page_right") => {
                matches!(node.role, Role::List | Role::ScrollView) || node.actions.iter().any(|a| a == "scroll")
            }
            (_, action) => node.actions.iter().any(|a| a == action),
        }
    }
}

/// The helper's `act` request: the element's identity as the last read gave it (`native.ax_id`),
/// and the action (by number, or a custom action by name).
pub fn request(ax_id: &str, plan: &Plan) -> Result<Value, String> {
    match plan {
        Plan::Ax(n) => Ok(json!({"op": "act", "ax": ax_id, "action": n})),
        Plan::Custom(name) => Ok(json!({"op": "act", "ax": ax_id, "custom": name})),
        Plan::Link { .. } => Ok(json!({"op": "act", "ax": ax_id, "action": ax::ACTIVATE})),
        Plan::Hold(_) => Err("a long press is simee's input, not the helper's".into()),
    }
}

/// The helper's answer to `act`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acted {
    /// Whether the app took the action (its AX error was 0).
    pub accepted: bool,
    /// The AX error the action answered (0 when accepted).
    pub ax_error: i64,
    /// A custom action's: whether the element has one by that name.
    pub offered: Option<bool>,
    /// A custom action's: the names the element lists.
    pub custom_actions: Option<Vec<String>>,
}

/// The helper's answer to `act`: `{t: "acted", ...}`, or an error whose code leads the message
/// (`stale: ...`, `unsupported: ...` for a runtime without the action calls, `extract: ...`).
pub fn parse_acted(body: &[u8]) -> Result<Acted, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("extract: the helper's act answer isn't JSON: {e}"))?;
    match v.get("t").and_then(Value::as_str) {
        Some("acted") => Ok(Acted {
            accepted: v.get("accepted").and_then(Value::as_bool).ok_or("extract: the helper's act answer has no `accepted`")?,
            ax_error: v.get("ax_error").and_then(Value::as_i64).unwrap_or(0),
            offered: v.get("offered").and_then(Value::as_bool),
            custom_actions: v
                .get("custom_actions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
        }),
        Some("error") => {
            let message = v.get("message").and_then(Value::as_str).unwrap_or("no message");
            let code = match v.get("code").and_then(Value::as_str) {
                Some("stale") => "stale",
                Some("unavailable") => "unsupported",
                _ => "extract",
            };
            Err(format!("{code}: the accessibility helper: {message}"))
        }
        _ => Err("extract: the helper answered act with something else".into()),
    }
}

/// The link `activate_link` activates under `node`: with no `text`, the node itself when it is a
/// link, else its first link; with `text`, the `occurrence`-th link (from 0, in reading order, the
/// node itself first) whose label is `text`, case ignored.
pub fn link_target<'a>(node: &'a A11yNode, text: Option<&str>, occurrence: usize) -> Option<&'a A11yNode> {
    let want = text.map(str::to_lowercase);
    let mut links = Vec::new();
    collect_links(node, &mut links);
    links
        .into_iter()
        .filter(|l| want.as_ref().is_none_or(|w| l.label.as_deref().map(str::to_lowercase).as_ref() == Some(w)))
        .nth(occurrence)
}

/// The links of `n`'s subtree in reading order. A link inside a link is the same link (WebKit
/// gives an `<a>` a link child holding its text), so a link's subtree isn't searched again.
fn collect_links<'a>(n: &'a A11yNode, out: &mut Vec<&'a A11yNode>) {
    if n.role == Role::Link {
        out.push(n);
        return;
    }
    for c in &n.children {
        collect_links(c, out);
    }
}

#[cfg(test)]
#[path = "ios_act_tests.rs"]
mod tests;
