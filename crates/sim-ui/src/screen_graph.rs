//! The screens of an app and what leads from one to the next, learned by watching the accessibility
//! tree (#4035): no code in the app, so it works for any app. `nav_graph`, `navigate_to` and
//! `explore` keep one [`Graph`] per app.
//!
//! **Screens.** [`sight`] reads which app a frame shows and what its screen looks like
//! (`sim_a11y::screen`'s fingerprint and name). [`Graph::see`] finds the screen it is: the same
//! fingerprint, or the same title on the same activity, since a screen's bars change while its
//! title stays. A screen's id is its name, with ` (2)` after it when another screen took that name.
//! A name is a guess from what the screen shows, or the app's own route when its AutoMobile SDK
//! reports one (#4553): two routes are two screens, however alike they look.
//!
//! **Transitions.** [`Graph::record`] keeps the call that led from one screen to another, as it can
//! be sent again: a point on the screen becomes the element there ([`selector_at`]). Text that was
//! typed and a link's query are left out of the file, and such a transition can't be replayed.
//!
//! **Paths.** [`Graph::path`] is the cheapest way between two screens. Besides what was recorded it
//! may go back the way a tap came, and start the app again to reach its first screen.
//!
//! Pure: no clock and no I/O. The SDK's graph, whose screens are the app's own routes, is `nav_graph`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sim_a11y::ios_ax::is_shell;
use sim_a11y::screen::{self, NameSource, ScreenFingerprint};
use sim_a11y::wire::{Node, ObserveFrame, Window};

use crate::selector::{Intent, Query, resolve_all};

/// The file format's version.
pub const VERSION: u32 = 1;

/// The calls that can lead to another screen, and are recorded.
pub const METHODS: [&str; 9] = ["tap", "swipe", "scroll", "button", "key", "act", "type", "open_url", "launch"];

/// What a call is made with, not what it does: left out of a recorded one.
const CALLER: [&str; 9] = ["device", "platform", "backend", "set", "owner", "wait_settled", "retry_if_no_change", "system_alerts", "frame"];

/// What a transition that isn't recorded costs beside a recorded one's 1: back the way a tap came,
/// and starting the app again.
const BACK_COST: u64 = 3;
const RESTART_COST: u64 = 6;
/// What each failed replay adds to a transition's cost.
const FAILED_COST: u64 = 4;

/// A frame's screen, as [`Graph::see`] takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sighting {
    /// The package or bundle id of the app in front.
    pub app: String,
    pub name: String,
    pub source: NameSource,
    pub print: ScreenFingerprint,
    /// Android: the activity in front.
    pub activity: Option<String>,
    /// Android: its window's title, when nothing on the screen names it. Often it is only the app's name.
    pub window: Option<String>,
}

/// The screen `frame` shows; `None` with no app window that has a tree.
pub fn sight(frame: &ObserveFrame) -> Option<Sighting> {
    let window = screen::foreground_app_window(frame)?;
    let root = window.root.as_ref()?.to_a11y();
    let app = screen::identity_package(frame.primary_window.as_ref(), window.app.as_deref())?.to_owned();
    let activity = frame.foreground_activity.clone();
    let mut name = screen::name(&root, activity.as_deref());
    // iOS says its bar's title, sheet and tab apart from the tree's texts.
    if let Some(c) = frame.screen_identity.as_ref().filter(|_| frame.platform == "ios").map(|i| &i.components) {
        let modal = c.modal_title.clone().filter(|t| !shell_says(frame, &app, t));
        let tiers = [(&modal, NameSource::Title), (&c.navigation_title, NameSource::Title), (&c.selected_tab, NameSource::Tab)];
        if let Some((t, source)) = tiers.into_iter().find_map(|(t, s)| Some((t.as_deref().map(str::trim).filter(|t| !t.is_empty())?, s))) {
            (name.name, name.source) = (t.to_owned(), source);
        }
    }
    if let Some(route) = screen::sdk_route_of(frame) {
        (name.name, name.source) = (route.to_owned(), NameSource::SdkRoute);
    }
    // A window nobody titled is called by its component.
    let title = window.title.as_deref().map(str::trim).filter(|t| !t.is_empty() && !t.contains('/'));
    let window = title.filter(|_| frame.platform == "android" && !titled(name.source)).map(str::to_owned);
    Some(Sighting { app, name: name.name, source: name.source, print: screen::fingerprint(&root), activity, window })
}

/// Whether `now` may still have the route of the screen `before` it: an app's SDK sends its routes some
/// time after it draws, so a screen that looks different under the same route may be the next one.
pub fn route_may_lag(before: &Sighting, now: &Sighting) -> bool {
    (before.source, now.source) == (NameSource::SdkRoute, NameSource::SdkRoute)
        && (&before.app, &before.name) == (&now.app, &now.name)
        && !screen::same_screen(&before.print, &now.print)
}

/// Whether `text` is the shell's (SpringBoard's), over another app: a permission prompt is over
/// whatever screen the app shows, and isn't one of its screens.
fn shell_says(frame: &ObserveFrame, app: &str, text: &str) -> bool {
    let shell = |w: &&Window| w.app.as_deref().is_some_and(is_shell);
    let says = |n: &Node| n.label.as_deref().is_some_and(|t| t.trim() == text.trim());
    !is_shell(app) && frame.windows.iter().filter(shell).filter_map(|w| w.root.as_ref()).any(|r| r.walk().into_iter().any(says))
}

/// A screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    /// The name it was found under.
    pub title: String,
    pub source: NameSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// What it looked like: a new look under a known title is kept as another.
    pub prints: Vec<ScreenFingerprint>,
    pub visits: u64,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
}

/// How many looks of one screen are kept.
const MAX_PRINTS: usize = 8;

/// A call that led from one screen to another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub id: u64,
    pub from: String,
    pub to: String,
    pub method: String,
    pub params: Map<String, Value>,
    /// Whether the call can be sent again as it is kept.
    pub replayable: bool,
    pub count: u64,
    /// Replays that ended on another screen since the last that worked.
    #[serde(default)]
    pub failures: u64,
    pub last_seen_ms: u64,
}

/// One step of a path.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub from: String,
    pub to: String,
    pub method: String,
    pub params: Map<String, Value>,
    /// The recorded transition; `None` for a step back or a restart nobody has made yet.
    pub id: Option<u64>,
}

impl Step {
    /// What tells it from another way between the same two screens.
    pub fn key(&self) -> String {
        json!([self.from, self.to, self.method, self.params]).to_string()
    }
}

/// An app's screens and transitions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Graph {
    pub version: u32,
    pub app: String,
    /// The screen the app starts on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    pub screens: BTreeMap<String, Screen>,
    pub transitions: Vec<Transition>,
}

/// Whether a title is one the app put on the screen: what a changed bar can't move.
fn titled(source: NameSource) -> bool {
    matches!(source, NameSource::User | NameSource::SdkRoute | NameSource::PaneTitle | NameSource::Title)
}

impl Graph {
    pub fn new(app: &str) -> Graph {
        Graph { version: VERSION, app: app.to_owned(), start: None, screens: BTreeMap::new(), transitions: Vec::new() }
    }

    pub fn parse(text: &str) -> Result<Graph, String> {
        let g: Graph = serde_json::from_str(text).map_err(|e| format!("not a screen graph: {e}"))?;
        if g.version == VERSION { Ok(g) } else { Err(format!("a screen graph of version {}, not {VERSION}", g.version)) }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// The id of the screen `s` shows, when it was seen before.
    pub fn find(&self, s: &Sighting) -> Option<&str> {
        let looks = |k: &&String| {
            let screen = &self.screens[*k];
            let routes = (s.source, screen.source) == (NameSource::SdkRoute, NameSource::SdkRoute);
            !routes
                && screen.activity == s.activity
                && screen.window == s.window
                && screen.prints.iter().any(|p| screen::same_screen(p, &s.print))
        };
        let named = |k: &&String| {
            let screen = &self.screens[*k];
            titled(s.source) && titled(screen.source) && screen.title == s.name && screen.activity == s.activity
        };
        self.screens.keys().find(named).or_else(|| self.screens.keys().find(looks)).map(String::as_str)
    }

    /// Notes that `s` is on screen, and answers its id. `arrived`: the screen before was another, so
    /// this is a visit.
    pub fn see(&mut self, s: &Sighting, arrived: bool, now_ms: u64) -> String {
        // A window title another activity has too is the app's name, not the screen's.
        let shared = |t: &String| self.screens.values().any(|o| o.window.as_ref() == Some(t) && o.activity != s.activity);
        let title = s.window.clone().filter(|t| s.source != NameSource::Tab && !shared(t)).unwrap_or_else(|| s.name.clone());
        let id = match self.find(s) {
            Some(id) => id.to_owned(),
            None => {
                let taken = |id: &str| self.screens.contains_key(id);
                (1..)
                    .map(|n| if n == 1 { title.clone() } else { format!("{title} ({n})") })
                    .find(|id| !taken(id))
                    .unwrap_or_else(|| title.clone())
            }
        };
        let screen = self.screens.entry(id.clone()).or_insert_with(|| Screen {
            title: title.clone(),
            source: s.source,
            activity: s.activity.clone(),
            window: s.window.clone(),
            prints: Vec::new(),
            visits: 0,
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
        });
        // Seen before its app said its route: it is that route's now, and a look-alike is another's.
        if s.source == NameSource::SdkRoute && screen.source != s.source {
            (screen.title, screen.source) = (s.name.clone(), s.source);
        }
        if !screen.prints.iter().any(|p| screen::same_screen(p, &s.print)) {
            if screen.prints.len() == MAX_PRINTS {
                screen.prints.remove(0);
            }
            screen.prints.push(s.print.clone());
        }
        screen.visits += u64::from(arrived || screen.visits == 0);
        screen.last_seen_ms = now_ms;
        id
    }

    /// Keeps the call that led from `from` to `to`, and answers its id. The same call again is counted.
    pub fn record(&mut self, from: &str, to: &str, method: &str, params: &Value, now_ms: u64) -> u64 {
        let (params, replayable) = kept(method, params);
        if method == "launch" && params.get("restart") != Some(&json!(false)) {
            self.start = Some(to.to_owned());
        }
        let same = |t: &&mut Transition| t.from == from && t.to == to && t.method == method && t.params == params;
        if let Some(t) = self.transitions.iter_mut().find(same) {
            t.count += 1;
            t.failures = 0;
            t.last_seen_ms = now_ms;
            return t.id;
        }
        let id = self.transitions.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        self.transitions.push(Transition {
            id,
            from: from.to_owned(),
            to: to.to_owned(),
            method: method.to_owned(),
            params,
            replayable,
            count: 1,
            failures: 0,
            last_seen_ms: now_ms,
        });
        id
    }

    /// A replay of transition `id` ended somewhere else.
    pub fn failed(&mut self, id: u64) {
        if let Some(t) = self.transitions.iter_mut().find(|t| t.id == id) {
            t.failures += 1;
        }
    }

    pub fn transition(&self, id: u64) -> Option<&Transition> {
        self.transitions.iter().find(|t| t.id == id)
    }

    /// The cheapest steps from `from` to `to`, without those whose [`Step::key`] is in `tried`.
    /// `back` is the platform's way back, `launch` whether the app may be started again.
    pub fn path(
        &self,
        from: &str,
        to: &str,
        tried: &BTreeSet<String>,
        back: Option<&(String, Map<String, Value>)>,
        launch: bool,
    ) -> Option<Vec<Step>> {
        let mut edges: Vec<(u64, Step)> = Vec::new();
        for t in self.transitions.iter().filter(|t| t.from != t.to) {
            let step = Step { from: t.from.clone(), to: t.to.clone(), method: t.method.clone(), params: t.params.clone(), id: Some(t.id) };
            if t.replayable {
                edges.push((1 + FAILED_COST * t.failures, step));
            }
            // A step the app itself took forward; `back` from a screen a Back or a launch led to goes elsewhere.
            if let (Some((method, params)), "tap" | "act") = (back, t.method.as_str()) {
                edges.push((
                    BACK_COST + FAILED_COST * t.failures,
                    Step { from: t.to.clone(), to: t.from.clone(), method: method.clone(), params: params.clone(), id: None },
                ));
            }
        }
        if let Some(start) = self.start.as_ref().filter(|_| launch) {
            let params = json!({"bundle_id": self.app, "restart": true}).as_object().cloned().unwrap_or_default();
            for from in self.screens.keys().filter(|s| *s != start) {
                edges.push((
                    RESTART_COST,
                    Step { from: from.clone(), to: start.clone(), method: "launch".into(), params: params.clone(), id: None },
                ));
            }
        }
        edges.retain(|(_, s)| !tried.contains(&s.key()));
        let mut best: BTreeMap<&str, (u64, Option<&Step>)> = BTreeMap::from([(from, (0, None))]);
        let mut open: BTreeSet<(u64, &str)> = BTreeSet::from([(0, from)]);
        while let Some((cost, at)) = open.pop_first() {
            if at == to {
                break;
            }
            for (price, step) in edges.iter().filter(|(_, s)| s.from == at) {
                let next = cost + price;
                if best.get(step.to.as_str()).is_none_or(|(c, _)| next < *c) {
                    best.insert(&step.to, (next, Some(step)));
                    open.insert((next, &step.to));
                }
            }
        }
        let mut steps = Vec::new();
        let mut at = to;
        while at != from {
            let step = best.get(at)?.1?;
            steps.push(step.clone());
            at = &step.from;
        }
        steps.reverse();
        Some(steps)
    }
}

/// `params` as a transition keeps them, and whether they are enough to make the call again.
fn kept(method: &str, params: &Value) -> (Map<String, Value>, bool) {
    let mut out = params.as_object().cloned().unwrap_or_default();
    out.retain(|k, v| !v.is_null() && !CALLER.contains(&k.as_str()));
    // What a person typed may be a password; what follows a link's `?` or `#` a token.
    let mut whole = true;
    if matches!(method, "type" | "act") {
        for k in ["text", "value"] {
            whole &= out.remove(k).is_none();
        }
    }
    if sim_core::redact::has_secret_url(method, params) {
        out = sim_core::redact::redact_content(method, &Value::Object(out)).as_object().cloned().unwrap_or_default();
        whole = false;
    }
    if let Some(url) = out.get("url").and_then(Value::as_str)
        && let Some(at) = url.find(['?', '#'])
    {
        let short = json!(url[..at]);
        out.insert("url".into(), short);
        whole = false;
    }
    (out, whole)
}

/// What `node` is called: its own text, else the first one inside it.
pub fn label_of(node: &Node) -> Option<&str> {
    let own = |n: &'_ Node| -> bool { n.label.as_deref().is_some_and(|l| !l.trim().is_empty()) };
    node.walk().into_iter().find(|n| own(n)).and_then(|n| n.label.as_deref()).map(str::trim)
}

/// The selector that finds the node `key` for a tap: its id or its text, with an `index` when others
/// share it. `None` for a node with neither.
pub fn selector_for(frame: &ObserveFrame, node: &Node) -> Option<Value> {
    let id = node.identifier.as_deref().filter(|i| !i.is_empty()).map(|i| ("elementId", i));
    let text = label_of(node).map(|t| ("text", t));
    let mut indexed = None;
    for (k, v) in id.into_iter().chain(text) {
        let mut map = Map::from_iter([(k.to_owned(), json!(v))]);
        let Some(found) = Query::from_json(&map).ok().and_then(|q| resolve_all(frame, &q, Intent::Tap).ok()) else { continue };
        let Some(at) = found.iter().position(|r| r.node.key == node.key) else { continue };
        if found.len() == 1 {
            return Some(Value::Object(map));
        }
        map.insert("index".into(), json!(at));
        indexed = indexed.or(Some(Value::Object(map)));
    }
    indexed
}

/// The selector of the smallest element at a point that takes a tap, for a call that gave pixels.
pub fn selector_at(frame: &ObserveFrame, x: f64, y: f64) -> Option<Value> {
    let inside = |n: &Node| {
        n.bounds.is_some_and(|b| {
            let (l, t) = (f64::from(b.x), f64::from(b.y));
            x >= l && y >= t && x < l + f64::from(b.width) && y < t + f64::from(b.height)
        })
    };
    let root = screen::foreground_app_window(frame)?.root.as_ref()?;
    let area = |n: &Node| n.bounds.map_or(i64::MAX, |b| i64::from(b.width) * i64::from(b.height));
    let hit =
        root.walk().into_iter().filter(|n| inside(n) && crate::explore::takes_tap(n, frame.platform == "ios")).min_by_key(|n| area(n))?;
    selector_for(frame, hit)
}

#[cfg(test)]
mod tests;
