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
//! - [`press_point`] is where simee's input may press the node: a point inside its box, on the
//!   screen, where the node is what a finger touches (no alert, keyboard, tab bar or other element
//!   drawn over it), or why there is none ([`Blocked`]). [`fallback_point`] is that point for the
//!   tap after a refused `click` or `focus`, taken from a read after the refusal and only when the
//!   node is still there as it was: an action that ran despite answering a failure is not run
//!   again.
//! - [`runtime_refusal`]: the action numbers are checked on iOS 26.5 through 27.2 and watchOS 27.2
//!   only; another runtime is refused before anything is sent. [`platform_refusal`]: nothing, a
//!   press included, runs on an Apple TV or a Vision Pro.
//! - [`global`]: how simee's input runs each `global_action` iOS has.
//!
//! The action numbers are UIKit's (UIAccessibility's `_iosAccessibilityPerformAction:withValue:`,
//! read from iOS 26.5's and checked on 26.5 and 27.2): only the ones listed here are ever sent;
//! others can crash the app that receives them (2014, scroll to a point, aborts SpringBoard when
//! its value isn't a point).

use serde_json::{Map, Value, json};

use super::ios_ax::{Observation, Screen, WindowKind};
use super::ios_wire::{self, window_ids};
use super::{A11yNode, Bounds, Role, clips, ios_windows};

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

/// The control a press went to in place of the node named, and why (#4452).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Promoted {
    /// The control's key in the read the press ran on.
    pub key: String,
    pub role: &'static str,
    pub label: Option<String>,
    /// `ancestor` (the nearest control around the node) or `label` (the switch or slider it labels).
    pub why: &'static str,
}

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
    /// `args.exact` on a press: act on the named node itself, not the control that owns it
    /// ([`IosAct::promotes`]).
    pub exact: bool,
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
                    takes(&["exact"])?;
                    Plan::Hold(HOLD_MS)
                }
                "press_and_hold" => {
                    takes(&["duration_ms", "exact"])?;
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
                        takes(if *n == ax::ACTIVATE { &["exact"] } else { &[] })?;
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
        let exact = match args.get("exact") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("`{action}`'s `args.exact` must be true or false")),
        };
        Ok(IosAct { window, key: key.to_owned(), action: action.to_owned(), plan, expect, exact })
    }

    /// The node the action is performed on, given the named `node` of window tree `root`: the
    /// control that owns it ([`IosAct::promotes`], [`super::ios_owner::owner_of`]), with where it
    /// went, else the node itself.
    pub fn target<'a>(&self, root: &'a A11yNode, node: &'a A11yNode) -> (&'a A11yNode, Option<Promoted>) {
        let owner = self.promotes().then(|| super::ios_owner::owner_of(root, node)).flatten();
        match owner {
            Some((control, why)) => {
                let promoted = Promoted {
                    key: ios_wire::key_of(root, control).unwrap_or_else(|| self.key.clone()),
                    role: control.role.as_str(),
                    label: control.label.clone(),
                    why: why.as_str(),
                };
                (control, Some(promoted))
            }
            None => (node, None),
        }
    }

    /// The key of the node the action went to: the owner's when it was promoted, else the one named.
    /// The tap after a refused `click` finds the node in the read after the refusal by it.
    pub fn press_key<'a>(&'a self, promoted: Option<&'a Promoted>) -> &'a str {
        promoted.map_or(self.key.as_str(), |p| p.key.as_str())
    }

    /// Whether the action goes to the control that owns the named node when it isn't one itself
    /// ([`super::ios_owner`], #4452): a `click` and a press held, as a tap or a long press on a
    /// label reaches its control, unless `args.exact` asks for the node itself.
    pub fn promotes(&self) -> bool {
        !self.exact && matches!(self.plan, Plan::Hold(_) | Plan::Ax(ax::ACTIVATE))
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

    /// Whether a refusal of this action is followed by a tap where a finger would press (`click`
    /// and `focus`: an element whose `accessibilityActivate` answers no, as XCUITest's tap does).
    pub fn taps_when_refused(&self) -> bool {
        matches!(self.plan, Plan::Ax(ax::ACTIVATE | ax::NATIVE_FOCUS))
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

/// The helper's `point` request: where the app wants an element pressed.
pub fn point_request(ax_id: &str) -> Value {
    json!({"op": "point", "ax": ax_id})
}

/// The helper's answer to `point`: the element's accessibility activation point as parts of its
/// box from its top left, `None` when it has none inside its box.
pub fn parse_point(body: &[u8]) -> Option<(f64, f64)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let at = |i: usize| v.get("at")?.get(i)?.as_f64().filter(|f| (0.0..=1.0).contains(f));
    Some((at(0)?, at(1)?))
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

/// A custom action's name as the app gave it. Some elements list the action's description in its
/// place, `Name:Edit mode\nTarget:0x0\nSelector:(null)`.
pub fn custom_name(raw: &str) -> &str {
    match raw.strip_prefix("Name:") {
        Some(rest) => rest.lines().next().unwrap_or_default().trim(),
        None => raw,
    }
}

/// How the element lists the custom action `name` when the helper found none by exactly that name
/// (and so performed nothing): the listed name to send instead.
pub fn listed_as<'a>(name: &str, acted: &'a Acted) -> Option<&'a str> {
    if acted.accepted || acted.offered != Some(false) {
        return None;
    }
    acted.custom_actions.iter().flatten().map(String::as_str).find(|raw| *raw != name && custom_name(raw) == name)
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

/// How simee's input runs a `global_action` on an iPhone or iPad ([`global`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Global {
    /// The Home button.
    Home,
    /// The Home button twice, which opens the App Switcher on every simulator (AutoMobile's
    /// `openRecentApps` does the same there).
    HomeTwice,
    /// A swipe from the screen's `edge`, in parts of the upright screen's width and height.
    Swipe { edge: &'static str, from: (f64, f64), to: (f64, f64) },
}

/// The global actions iOS has.
pub const GLOBALS: [&str; 4] = ["home", "recents", "notifications", "quick_settings"];

/// How `global_action`'s `action` runs, `None` when iOS has no such action. Notification Center
/// comes down from the top left, clear of Control Center's corner. Control Center comes down from
/// the top right, or up from the bottom on an iPhone with a Home button.
pub fn global(action: &str, home_button_phone: bool) -> Option<Global> {
    Some(match action {
        "home" => Global::Home,
        "recents" => Global::HomeTwice,
        "notifications" => Global::Swipe { edge: "top", from: (0.2, 0.0), to: (0.2, 0.7) },
        "quick_settings" if home_button_phone => Global::Swipe { edge: "bottom", from: (0.5, 1.0), to: (0.5, 0.4) },
        "quick_settings" => Global::Swipe { edge: "top", from: (0.93, 0.0), to: (0.93, 0.6) },
        _ => return None,
    })
}

/// A runtime's version, major and minor.
type Version = (u32, u32);

/// The runtimes the action numbers were checked on, first and last: iOS 26.5 through 27.2, and
/// watchOS 27.2 (#2522).
pub const VERIFIED_RUNTIMES: [(&str, Version, Version); 2] = [("iOS", (26, 5), (27, 2)), ("watchOS", (27, 2), (27, 2))];

/// Why neither an accessibility action nor a press reaches a node of an Apple TV or a Vision Pro:
/// their input isn't a touch, and their apps refuse the actions (tvOS 26.5: activate and escape
/// answer -25200; visionOS 27.2: activate does).
pub fn platform_refusal(runtime_id: &str) -> Option<&'static str> {
    let tail = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    match tail.split('-').next() {
        Some("tvOS") => Some(
            "an Apple TV has no touches and its apps refuse accessibility actions: move focus to the element with focus_navigate, `select: true` to press it",
        ),
        Some("xrOS") => Some(
            "visionOS's apps refuse accessibility actions, and a node's box there isn't in the screen's space to press: use vision's gaze and pinch",
        ),
        _ => None,
    }
}

/// Why the accessibility actions aren't sent on a device of `runtime_id`
/// (`com.apple.CoreSimulator.SimRuntime.iOS-27-2`), or `None` when its runtime is one of
/// [`VERIFIED_RUNTIMES`]: UIKit's action numbers are private, and a wrong one can abort the app
/// that receives it.
pub fn runtime_refusal(runtime_id: &str) -> Option<String> {
    let tail = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let version = tail.split_once('-').and_then(|(name, rest)| {
        let mut parts = rest.split('-').map_while(|p| p.parse::<u32>().ok());
        Some((name, (parts.next()?, parts.next().unwrap_or(0))))
    });
    let verified = |(name, v): (&str, Version)| VERIFIED_RUNTIMES.iter().any(|&(n, low, high)| n == name && (low..=high).contains(&v));
    if version.is_some_and(verified) {
        return None;
    }
    let runtime = match version {
        Some((name, (a, b))) => format!("{name} {a}.{b}"),
        None if runtime_id.is_empty() => "unknown".to_owned(),
        None => tail.to_owned(),
    };
    let checked: Vec<String> = VERIFIED_RUNTIMES
        .iter()
        .map(|&(name, low, high)| match low == high {
            true => format!("{name} {}.{}", low.0, low.1),
            false => format!("{name} {}.{} through {}.{}", low.0, low.1, high.0, high.1),
        })
        .collect();
    Some(format!(
        "node actions are verified on {} (UIKit's action numbers are private and a wrong one can abort the \
         app); this device's runtime is {runtime}. long_click and press_and_hold, simee's input, still run",
        checked.join(" and ")
    ))
}

/// Why simee's input can't press a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// No part of the node's box is on the screen (or it has no box).
    OffScreen,
    /// Every point tried inside the node's box on the screen has something else on top.
    Covered(Cover),
    /// The node is drawn by another process inside its window (a remote view: the share sheet on
    /// iOS 27.2), whose boxes the helper read in that view's own space, not the screen's, and
    /// observe couldn't place in the window's (no `native.remote_view`: the helper gave no frame).
    Remote,
}

/// What is drawn over a node at a point: an element of the node's window or of a window above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    /// The window's `id` in the frame, and its kind.
    pub window: i64,
    pub kind: WindowKind,
    pub role: Role,
    pub label: Option<String>,
    /// The element's structural key (`native.key`, before a frame's `#n` suffix).
    pub key: Option<String>,
    /// Where it was found on top.
    pub at: (i32, i32),
}

/// How the reason for [`Blocked::Covered`] starts.
pub const COVERED: &str = "the node is covered where a press would land";

impl Blocked {
    /// Why, in a sentence that names what covers the node.
    pub fn reason(&self) -> String {
        match self {
            Blocked::OffScreen => {
                "the node has no box on the screen to press: show_on_screen or scroll to it, then observe again".to_owned()
            }
            Blocked::Remote => "the node is drawn by another process (a remote view, such as the share sheet), and its box isn't in \
                                 the screen's space: nothing was sent"
                .to_owned(),
            Blocked::Covered(c) => {
                let role = serde_json::to_value(c.role).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
                let what = match &c.label {
                    Some(l) => format!("{role} `{l}`"),
                    None => role,
                };
                let key = c.key.as_deref().map(|k| format!(", key `{k}`")).unwrap_or_default();
                format!(
                    "{COVERED}: the {} window {}'s {what}{key} is on top at ({}, {}); nothing was \
                     sent (dismiss it, or scroll the node clear, then observe again)",
                    ios_wire::kind(c.kind),
                    c.window,
                    c.at.0,
                    c.at.1
                )
            }
        }
    }
}

/// Where simee's input may press `target` (a node of the window `window` of the read `o`, taken
/// from `screen`, whose interface is turned `rotation` clockwise quarter turns from portrait): the
/// first point inside its box, on the display and in its window, where the node
/// (or an element inside it) is on top there and a margin (16 points, at most a quarter of the
/// node's box) away on each side, so a sliver showing past a bar isn't pressed. The center is tried first, then points spread over the
/// visible part of the box, nearest the center first.
///
/// The node's box is first clipped to the scroll views and lists that hold it ([`clips`]); a
/// node scrolled wholly out of one (`visible: false`) is off the screen.
///
/// On top means, in this read: no window above the node's (`ios_wire`'s order: alerts, the
/// keyboard, then apps' windows; over an app's node, SpringBoard's windows too) draws there, and in
/// the node's window no later overlapping element holds the point. An alert window and Control Center draw everywhere
/// they span, and the keyboard's and SpringBoard's windows wherever an element smaller than the
/// window is (SpringBoard's status bar, Dynamic Island, and banners). In an app's window, an element whose box spans
/// the whole window (a window's root and the containers UIKit stacks over it), and an unlabeled
/// group with no actions whose box holds the node's whole box (a floating bar's host view laid over
/// the content), and a view that passes touches on, draw nothing of their own and cover nothing.
/// Neither does a window on another of the device's screens (`apart`).
pub fn press_point(o: &Observation, window: i64, target: &A11yNode, screen: Screen, rotation: u8) -> Result<(i32, i32), Blocked> {
    press_point_at(o, window, target, None, screen, rotation)
}

/// [`press_point`], trying first the point the app gives as the node's activation point
/// ([`parse_point`]; a control in the corner of a larger element), when it has one. That point is
/// the app's word, so another element near it doesn't rule it out, only one over it.
pub fn press_point_at(
    o: &Observation,
    window: i64,
    target: &A11yNode,
    activation: Option<(f64, f64)>,
    screen: Screen,
    rotation: u8,
) -> Result<(i32, i32), Blocked> {
    press_point_in(o, &window_ids(o), (window, target), activation, screen, rotation)
}

/// [`press_point_at`] with `o`'s windows and their ids given, topmost first ([`window_ids`]'s, or
/// those of the frame `o` was made from, [`super::ios_press`]).
pub(super) fn press_point_in(
    o: &Observation,
    order: &[(usize, i64)],
    (window, target): (i64, &A11yNode),
    activation: Option<(f64, f64)>,
    screen: Screen,
    rotation: u8,
) -> Result<(i32, i32), Blocked> {
    let Some(place) = order.iter().position(|&(_, id)| id == window) else {
        return Err(Blocked::OffScreen);
    };
    // The helper's boxes are in the turned interface's pixels (`ios_wire`), and so are the upright
    // screen's pixels `input tap` takes: the point is clipped to, and pressed in, that display.
    let (width, height) = ios_wire::display_size(screen, rotation);
    let screen_box = Bounds { x: 0, y: 0, width: to_i32(width), height: to_i32(height) };
    let own = &o.windows[order[place].0];
    let Some(visible) = target.bounds.and_then(|b| intersect(b, screen_box)).and_then(|b| intersect(b, own.bounds.unwrap_or(screen_box)))
    else {
        return Err(Blocked::OffScreen);
    };
    let mut lineage = Vec::new();
    if !target.visible || !ancestors(&own.root, target, &mut lineage) {
        return Err(Blocked::OffScreen);
    }
    if remote(&own.root, &lineage) {
        return Err(Blocked::Remote);
    }
    // Only the part inside the scroll views and lists that hold the node shows (#4190).
    let mut visible = visible;
    for clip in lineage[..lineage.len() - 1].iter().filter(|n| clips(n)).filter_map(|n| n.bounds) {
        visible = intersect(visible, clip).ok_or(Blocked::OffScreen)?;
    }
    let mut first_cover = None;
    let whole = target.bounds.unwrap_or(visible);
    // SpringBoard's windows are stacked under apps' in a frame, but some draw over an app: the
    // status bar, the Dynamic Island, banners. Over an app's node they count as
    // above it wherever they draw (an element smaller than the window).
    let springboard: Vec<(usize, i64)> = if own.kind == WindowKind::Application {
        order[place + 1..].iter().copied().filter(|&(i, _)| o.windows[i].kind == WindowKind::System).collect()
    } else {
        Vec::new()
    };
    let on_top = |(x, y): (i32, i32), edge: i32| {
        order[..place]
            .iter()
            .chain(&springboard)
            .filter(|&&(i, _)| !apart(&o.windows[i], own))
            .find_map(|&(i, id)| above(o, (i, id), own, (screen_box, whole), edge, (x, y)))
            .or_else(|| within(own, window, screen_box, whole, &lineage, x, y))
    };
    let edge = (WINDOW_EDGE * screen.scale).round() as i32;
    if let Some((fx, fy)) = activation {
        let part = |from: i32, len: i32, f: f64| from + (f64::from((len - 1).max(0)) * f).round() as i32;
        let at = (part(whole.x, whole.width, fx), part(whole.y, whole.height, fy));
        if at != whole.center() && visible.contains(at.0, at.1) && on_top(at, edge).is_none() {
            return Ok(at);
        }
    }
    // A touch isn't a pixel, and an accessibility box isn't exactly where a view takes touches: the
    // points a margin away on each side must be the node's too (16 points, at most a quarter of the
    // node's box), so a sliver of a node showing past a bar isn't pressed.
    let margin = ((16.0 * screen.scale).round() as i32).min(whole.width / 4).min(whole.height / 4).max(0);
    for (x, y) in candidates(whole, visible) {
        let cover = on_top((x, y), edge).or_else(|| {
            [(x - margin, y), (x + margin, y), (x, y - margin), (x, y + margin)].into_iter().find_map(|p| {
                // Beside the node is fine (a margin past a small node's edge); another element there isn't.
                if !visible.contains(p.0, p.1) && !whole.contains(p.0, p.1) {
                    return None;
                }
                on_top(p, 0)
            })
        });
        match cover {
            None => return Ok((x, y)),
            Some(c) => {
                first_cover.get_or_insert(c);
            }
        }
    }
    Err(first_cover.map_or(Blocked::OffScreen, Blocked::Covered))
}

/// [`fallback_point`]'s answer for a node that isn't as it was before the refused action.
pub const CHANGED: &str = "the node changed after the app refused the action (it may have run anyway): no tap was sent; observe again";

/// The point the tap after a refused `click` or `focus` lands on, from `after`, a read taken after
/// the refusal: [`press_point_at`] there (`activation` the node's in that read), only when the node (window `window`, key `key`) is in it and
/// unchanged from `before` (the read the action was sent on): its text, state and its window's
/// element count the same. Otherwise why there is no tap: the action may have run despite the
/// failure it answered (a web field takes focus and answers one), and a second attempt would run it
/// twice.
pub fn fallback_point(
    before: &Observation,
    after: &Observation,
    window: i64,
    key: &str,
    activation: Option<(f64, f64)>,
    screen: Screen,
    rotation: u8,
) -> Result<(i32, i32), String> {
    let (w0, n0) = ios_wire::locate(before, window, key).ok_or(CHANGED)?;
    let (w1, n1) = ios_wire::locate(after, window, key).ok_or(CHANGED)?;
    let same = n0.label == n1.label
        && n0.value == n1.value
        && n0.checked == n1.checked
        && n0.selected == n1.selected
        && n0.focused == n1.focused
        && n0.enabled == n1.enabled
        && w0.root.count() == w1.root.count();
    if !same {
        return Err(CHANGED.to_owned());
    }
    press_point_at(after, window, n1, activation, screen, rotation).map_err(|b| b.reason())
}

fn to_i32(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// The overlap of two boxes; `None` when they don't overlap.
pub(crate) fn intersect(a: Bounds, b: Bounds) -> Option<Bounds> {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    (right > left && bottom > top).then(|| Bounds::from_corners(left, top, right, bottom))
}

/// Whether `n`'s box holds all of `whole` (or `n` has none): it draws nothing of its own there. One
/// short of an edge by a pixel or two still does: under Display Zoom iOS rounds a full-screen view to
/// the picture it stretches (2621 of 2622 pixels on a zoomed iPhone 17, iOS 27.2).
fn spans(n: &A11yNode, whole: Bounds) -> bool {
    n.bounds.is_none_or(|b| {
        let short = if whole.width.min(whole.height) > 100 * ROUNDED { ROUNDED } else { 0 };
        b.x <= whole.x + short
            && b.y <= whole.y + short
            && b.x + b.width >= whole.x + whole.width - short
            && b.y + b.height >= whole.y + whole.height - short
    })
}

/// How many pixels short of a large view's edge rounding leaves a box that fills it ([`spans`]).
const ROUNDED: i32 = 2;

/// The points to try: the box's center when it is visible, then a 5 by 5 spread over the visible
/// part, nearest its center first.
fn candidates(whole: Bounds, visible: Bounds) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    let c = whole.center();
    if visible.contains(c.0, c.1) {
        out.push(c);
    }
    const STEPS: [i32; 5] = [50, 25, 75, 10, 90];
    let mut spread: Vec<(i32, i32, i32)> = Vec::new();
    for fy in STEPS {
        for fx in STEPS {
            let x = visible.x + (visible.width - 1) * fx / 100;
            let y = visible.y + (visible.height - 1) * fy / 100;
            spread.push(((fx - 50).pow(2) + (fy - 50).pow(2), x, y));
        }
    }
    spread.sort_by_key(|&(d, ..)| d);
    for (_, x, y) in spread {
        if !out.contains(&(x, y)) {
            out.push((x, y));
        }
    }
    out
}

/// The path from `n` down to `target` (both included); false when `target` isn't under `n`.
fn ancestors<'a>(n: &'a A11yNode, target: &A11yNode, path: &mut Vec<&'a A11yNode>) -> bool {
    path.push(n);
    if std::ptr::eq(n, target) || n.children.iter().any(|c| ancestors(c, target, path)) {
        return true;
    }
    path.pop();
    false
}

/// Whether the node at the end of `lineage` (its path from `root`) is in a remote view whose boxes
/// are still in that view's own space: a node on the path in another window context than the
/// window's root (the helper reads a remote view's boxes in its own space: the share sheet's start
/// at the window's top left though it shows at the bottom), unless observe placed the node in the
/// window's space (`native.remote_view`, #2838). Web content, read without a context, isn't remote.
fn remote(root: &A11yNode, lineage: &[&A11yNode]) -> bool {
    let context = |n: &A11yNode| n.native.get("window_context").and_then(Value::as_u64);
    let Some(own) = context(root) else { return false };
    let placed = lineage.last().is_some_and(|n| n.native.get("remote_view").and_then(Value::as_bool) == Some(true));
    !placed && lineage.iter().any(|n| context(n).is_some_and(|c| c != own))
}

/// UIKit's dimming views, behind a sheet or a popover: a touch there dismisses it, so they cover
/// what is under them wherever they span (`_UIPopoverDimmingView` is "dismiss popup" behind the
/// share sheet on iOS 27.2).
fn dims(n: &A11yNode) -> bool {
    n.native.get("class").and_then(Value::as_str).is_some_and(|c| matches!(c, "UIDimmingView" | "_UIPopoverDimmingView"))
        || n.identifier.as_deref() == Some("PopoverDismissRegion")
}

/// Whether `n` is a view of the UIKit class `class` or, where the helper says so, of a subclass.
fn is(n: &A11yNode, class: &str) -> bool {
    ["class", "base_class"].iter().any(|k| n.native.get(*k).and_then(Value::as_str) == Some(class))
}

/// Whether `n` is a view UIKit gives no touches (`user_interaction_enabled` is false). A dimming view
/// always counts as touched: the presentation around it takes the touch.
fn untouched(n: &A11yNode) -> bool {
    !dims(n) && n.native.get("user_interaction_enabled").and_then(Value::as_bool) == Some(false)
}

/// Whether `n`, in an app's window `window`, draws nothing of its own over a node whose box is
/// `node`: it spans the window (and isn't a dimming view, [`dims`]), it is an unlabeled group
/// with no actions holding the node's box, or it is of a class that passes touches on
/// ([`super::hit::PASS_THROUGH`]: on an iPad each column has a floating bar's container of its own,
/// as large as the column and labeled `Toolbar`).
fn host(n: &A11yNode, window: Bounds, node: Bounds) -> bool {
    if dims(n) {
        return false;
    }
    if n.native.get("class").and_then(Value::as_str).is_some_and(|c| super::hit::PASS_THROUGH.contains(&c)) {
        return true;
    }
    let holds = n
        .bounds
        .is_none_or(|b| b.x <= node.x && b.y <= node.y && b.x + b.width >= node.x + node.width && b.y + b.height >= node.y + node.height);
    spans(n, window) || (n.role == Role::Group && n.label.as_deref().is_none_or(|l| l.trim().is_empty()) && n.actions.is_empty() && holds)
}

/// The empty view a process keeps where the keyboard goes. The keyboard is another process's, a window of
/// its own while it is up, and SpringBoard keeps these after it has gone (iOS 27.2, #5107).
fn stand_in(n: &A11yNode) -> bool {
    n.native.get("class").and_then(Value::as_str) == Some("_UIRemoteKeyboardPlaceholderView")
}

/// The shade SpringBoard's home screen draws behind the status bar. A folded iPhone Duo's home screen window
/// keeps it, 300 pixels tall across the screen, while an app is in front (iOS 27.2, #4052).
fn shade(n: &A11yNode) -> bool {
    n.native.get("class").and_then(Value::as_str) == Some("SBStatusBarLegibilityGradientView")
}

/// Whether `n` holds the keyboard and (`x`, `y`) is outside it: nothing inside takes a touch there,
/// whatever its box says. A keyboard slid off the screen keeps its elements below it, and the one behind
/// its predictions is taller than the screen (iOS 27.2: 3630 pixels, from 1800 above the keyboard).
fn beside_keyboard(n: &A11yNode, x: i32, y: i32) -> bool {
    n.native.get("class").and_then(Value::as_str) == Some(crate::act::KEYBOARD_HOST) && n.bounds.is_some_and(|b| !b.contains(x, y))
}

/// The topmost element of `n`'s subtree that draws at (`x`, `y`), with its ancestors: the later of
/// overlapping siblings on top, and an element `passes` names claiming the point only through a
/// child that draws there. Children are searched even where their parent's box doesn't hold the
/// point: an accessibility box isn't clipped to its parent's (a floating bar's search field sits
/// under a group of no size). An element scrolled out of sight (`visible: false`) claims nothing.
/// Neither does one `dead` names, with all that is inside it. What is on a navigation bar is above the
/// page beside it, though the bar comes first; the bar's empty parts stay below, so a row that shows
/// through them can be pressed.
fn top<'a>(
    n: &'a A11yNode,
    x: i32,
    y: i32,
    dead: &dyn Fn(&A11yNode) -> bool,
    passes: &dyn Fn(&A11yNode) -> bool,
    path: &mut Vec<&'a A11yNode>,
) -> bool {
    if dead(n) {
        return false;
    }
    path.push(n);
    for c in n.children.iter().rev() {
        // A navigation controller draws its bar over its page, but lists the bar first.
        if is(c, "UINavigationTransitionView") {
            for bar in n.children.iter().filter(|b| is(b, "UINavigationBar") && !dead(b)) {
                path.push(bar);
                if bar.children.iter().rev().any(|c| top(c, x, y, dead, passes, path)) {
                    return true;
                }
                path.pop();
            }
        }
        if top(c, x, y, dead, passes, path) {
            return true;
        }
    }
    // A row scrolled out of its list (`visible: false`) draws nothing where its box says (#4190).
    if !n.visible || n.bounds.is_none_or(|b| !b.contains(x, y)) || passes(n) {
        path.pop();
        return false;
    }
    true
}

fn cover(w: &super::ios_ax::Window, id: i64, n: &A11yNode, at: (i32, i32)) -> Cover {
    let key = n.native.get("key").and_then(Value::as_str).map(str::to_owned);
    Cover { window: id, kind: w.kind, role: n.role, label: n.label.clone(), key, at }
}

/// How far outside the front app's window, in points, iPadOS still gives it a touch (#4746): about 5
/// on iPadOS 27.2, tiled or floating, as AutoMobile measured; 8 leaves it room, as its runner does.
const WINDOW_EDGE: f64 = 8.0;

/// What the window `i` of `o` (`id`), above the node's (whose box is `node`), draws at (`x`, `y`). An
/// alert window, or Control Center, draws everywhere it spans once it shows anything (what's under it takes no
/// touches), named by its first labeled element; the keyboard is opaque wherever an element
/// smaller than its window is. Another app's window that isn't the whole screen (iPadOS, #4451) is
/// opaque, but under the window menu SpringBoard's switcher draws; the frame that window has around
/// an app's window covers nothing itself. `own` is the node's window. Another app's window reaches
/// `edge` pixels past its box ([`WINDOW_EDGE`]).
fn above(
    o: &Observation,
    (i, id): (usize, i64),
    own: &super::ios_ax::Window,
    (screen, node): (Bounds, Bounds),
    edge: i32,
    (x, y): (i32, i32),
) -> Option<Cover> {
    let w = &o.windows[i];
    let whole = w.bounds.unwrap_or(screen);
    let windowed = w.kind == WindowKind::Application && whole != screen;
    let edge = if windowed && w.pid != own.pid { edge } else { 0 };
    let touched = Bounds { x: whole.x - edge, y: whole.y - edge, width: whole.width + 2 * edge, height: whole.height + 2 * edge };
    if !touched.contains(x, y) {
        return None;
    }
    let mut path = Vec::new();
    let is_switcher = |w: &super::ios_ax::Window| w.class.as_deref() == Some(ios_windows::SWITCHER_CLASS);
    if windowed && is_switcher(own) {
        return None;
    }
    let switcher = is_switcher(w);
    let framed = |n: &A11yNode| switcher && ios_windows::frames(n, o);
    let passes = |n: &A11yNode| {
        stand_in(n) || shade(n) || if w.kind == WindowKind::Application { host(n, whole, node) } else { spans(n, whole) || framed(n) }
    };
    if top(&w.root, x, y, &|n| beside_keyboard(n, x, y), &passes, &mut path) {
        return path.last().map(|n| cover(w, id, n, (x, y)));
    }
    if windowed && w.pid != own.pid || (w.kind == WindowKind::Alert || super::ios_ax::covers_apps(w)) && draws(&w.root, whole) {
        return Some(cover(w, id, first_labeled(&w.root).unwrap_or(&w.root), (x, y)));
    }
    None
}

/// Whether two windows are on different screens of the device, by the display UIKit says each is on
/// (`window_display`; where either doesn't say, they aren't). An iPhone Duo's SpringBoard keeps a home
/// screen window, icons and all, on the screen not in use, and the read lists it with the rest (#5917).
fn apart(a: &super::ios_ax::Window, b: &super::ios_ax::Window) -> bool {
    let display = |w: &super::ios_ax::Window| w.root.native.get("window_display").and_then(Value::as_i64);
    display(a).zip(display(b)).is_some_and(|(a, b)| a != b)
}

/// Whether anything in `n`'s subtree draws (has a box smaller than `whole`).
fn draws(n: &A11yNode, whole: Bounds) -> bool {
    (!spans(n, whole) && n.bounds.is_some_and(|b| b.width > 0 && b.height > 0)) || n.children.iter().any(|c| draws(c, whole))
}

fn first_labeled(n: &A11yNode) -> Option<&A11yNode> {
    if n.label.as_deref().is_some_and(|l| !l.trim().is_empty()) {
        return Some(n);
    }
    n.children.iter().find_map(first_labeled)
}

/// What covers the node whose path from its window's root is `lineage` at (`x`, `y`) in its own
/// window `w`: the topmost element there, unless that is the node, inside it, one of its
/// ancestors (nothing else drawing there), or the node read [`twice`] or [`echoed`].
fn within(w: &super::ios_ax::Window, id: i64, screen: Bounds, node: Bounds, lineage: &[&A11yNode], x: i32, y: i32) -> Option<Cover> {
    let whole = w.bounds.unwrap_or(screen);
    // In a remote view placed in the window (#2838), the view is the service's window: an element
    // of it spanning the view (the service's root and the containers it stacks over it, the share
    // sheet's floating `Toolbar` on iOS 27.2) draws nothing of its own there either. A dimming view
    // still covers ([`dims`]), as in [`host`].
    let view = lineage.iter().rev().find(|n| n.native.contains_key("remote_offset")).and_then(|n| n.bounds);
    let in_view =
        |n: &A11yNode| !dims(n) && view.is_some_and(|v| n.native.get("remote_view").and_then(Value::as_bool) == Some(true) && spans(n, v));
    // UIKit gives a view with user interaction off no touch, nor anything inside it (an iPad menu's
    // glass, drawn after its list on iOS 27.2, #5498). What holds the node is still looked into.
    // Nor does a scroll bar: iOS 27.2 lists an alert's over its text field, though nothing there scrolls.
    let scroll_bar = |n: &A11yNode| n.native.get("class").and_then(Value::as_str) == Some(crate::hit::SCROLL_BAR);
    let dead = |n: &A11yNode| (untouched(n) || scroll_bar(n)) && !lineage.iter().any(|l| std::ptr::eq(*l, n));
    let mut path = Vec::new();
    if !top(&w.root, x, y, &dead, &|n| host(n, whole, node) || in_view(n), &mut path) {
        return None;
    }
    let target = lineage.last()?;
    if path.iter().any(|n| std::ptr::eq(*n, *target)) {
        return None;
    }
    let deepest = path.last()?;
    if lineage.iter().any(|n| std::ptr::eq(*n, *deepest)) {
        return None;
    }
    if twice(lineage, &path) || echoed(lineage, &path) {
        return None;
    }
    Some(cover(w, id, deepest, (x, y)))
}

/// Whether the topmost element, at the end of `path` (its path from the window's root), is the
/// node at the end of `lineage` (the node's path from there) or an element inside it read a second
/// time (#3447: iOS 27.2's Settings > Accessibility, read with automation mode off, lists each row
/// both in the list's scroll view and again in the list, with the same box). Where `path` leaves
/// `lineage`, it enters a [`twin`] of the node or of one of its ancestors below that point (a copy
/// hung beside it); from there it follows the copy down to the node's depth, each element the
/// [`same`] as the one on `lineage`, and below that [`mirrors`] the node's own subtree. A copy that
/// stops above the node, or holds something the node doesn't, is not the node.
fn twice(lineage: &[&A11yNode], path: &[&A11yNode]) -> bool {
    let Some(split) = path.iter().zip(lineage).position(|(p, l)| !std::ptr::eq(*p, *l)) else { return false };
    let copy = &path[split..];
    (split..lineage.len()).any(|k| {
        let original = &lineage[k..];
        let depth = original.len();
        copy.len() >= depth
            && twin(copy[0], original[0])
            && copy[1..depth].iter().zip(&original[1..]).all(|(p, l)| same(p, l))
            && mirrors(&copy[depth - 1..], original[depth - 1])
    })
}

/// Whether the topmost element, at the end of `path`, is SwiftUI's echo of the node at the end of
/// `lineage`: a SwiftUI element beside it, without children, of one of three kinds. The first two are in
/// its exact box.
///
/// A nameless one (#5847): SwiftUI lists what a button's label is made of inside the button, each part
/// several times in one box: iOS 27.2 has a nameless button before and after the one named like the text
/// (`button#player/button[8]`, `[9]` and `[10]`), and a press on any of them is the outer button's. It is
/// in a button and has the node's role, and nothing to tell it by: no label, value or identifier.
///
/// The node's container: SwiftUI lists the view around a button as a group before and after it, with the
/// button's own label and identifier (an icon button of a prototype on iOS 27.2). It has no value and
/// nothing to press.
///
/// A part of the node (#4052): SwiftUI lists what a text field is made of as groups after it (its line, the
/// box around its text), and a button that is alone in a row has the row's box, with the button's own box
/// beside it. Such a group is inside the node's box and has the node's identifier, no name and nothing to press.
fn echoed(lineage: &[&A11yNode], path: &[&A11yNode]) -> bool {
    let ([.., holder, node], [.., beside, echo]) = (lineage, path) else { return false };
    let swiftui = |n: &A11yNode| n.native.get("class").and_then(Value::as_str) == Some("SwiftUI.AccessibilityNode");
    let nothing = |text: &Option<String>| text.as_deref().is_none_or(|t| t.trim().is_empty());
    let nameless = || holder.role == Role::Button && node.role == echo.role && nothing(&echo.label) && nothing(&echo.identifier);
    let container = || {
        echo.role == Role::Group
            && !echo.is_interactive()
            && !(nothing(&echo.label) && nothing(&echo.identifier))
            && node.label == echo.label
            && node.identifier == echo.identifier
    };
    let part = || {
        echo.role == Role::Group
            && !echo.is_interactive()
            && nothing(&echo.label)
            && !nothing(&echo.identifier)
            && node.identifier == echo.identifier
            && node.bounds.zip(echo.bounds).is_some_and(|(n, e)| intersect(n, e) == Some(e))
    };
    // A text field is UIKit's own view, listed among SwiftUI's elements.
    let field = || is(node, "SwiftUI.UIKitTextField") || is(node, "UITextField") || is(node, "UITextView");
    std::ptr::eq(*holder, *beside)
        && swiftui(echo)
        && nothing(&echo.value)
        && echo.children.is_empty()
        && (swiftui(node) && node.bounds.is_some() && node.bounds == echo.bounds && (nameless() || container())
            || (swiftui(node) || field()) && part())
}

/// Whether `copy`, a path down from a copy of `of`, reads element for element like `of`'s own
/// subtree: each element after the first is the [`same`] as the child at its position of the
/// element it mirrors.
fn mirrors(copy: &[&A11yNode], of: &A11yNode) -> bool {
    let mut original = of;
    copy.windows(2).all(|pair| {
        let Some(i) = pair[0].children.iter().position(|c| std::ptr::eq(c, pair[1])) else { return false };
        match original.children.get(i) {
            Some(c) if same(pair[1], c) => {
                original = c;
                true
            }
            _ => false,
        }
    })
}

/// Whether `a` is `b` exposed a second time: another element with the same role, label, identifier,
/// box and traits, and a label and a box to tell it by.
fn twin(a: &A11yNode, b: &A11yNode) -> bool {
    !std::ptr::eq(a, b) && a.bounds.is_some() && a.label.as_deref().is_some_and(|l| !l.trim().is_empty()) && same(a, b)
}

/// Whether `a` and `b` read alike: the same role, label, identifier, box and traits.
fn same(a: &A11yNode, b: &A11yNode) -> bool {
    a.role == b.role
        && a.label == b.label
        && a.identifier == b.identifier
        && a.bounds == b.bounds
        && a.native.get("traits") == b.native.get("traits")
}

#[cfg(test)]
#[path = "ios_act_tests.rs"]
mod tests;
