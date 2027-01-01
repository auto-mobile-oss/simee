//! Which iOS screen is showing, with a key that doesn't change with the device's language (#4086,
//! docs/research/ios-screen-identity.md). The reader library `launch {nav_reader: true}` inserts
//! into an app (`crates/sim-api-engine/native/navreader.m`) appends a JSON line to
//! `$TMPDIR/simee-nav/<pid>.jsonl` each time the front window's controller tree changes; [`Reader`]
//! turns those lines into [`Reading`]s.
//!
//! A screen has three parts, kept apart: a **key** that is the same in every language and run, a
//! **name** for people (a title, localized), and where the key came from ([`Source`]). Keys come
//! from one strong signal per controller, in a fixed order:
//!
//! 1. [`Source::Presentation`]: an alert or action sheet over a screen: that screen's key and the kind.
//! 2. [`Source::Value`]: a destination pushed with `navigationDestination(for:)`: the value's type,
//!    and its case when it is an enum (`ScreenIdSwiftUI.Route.item`), which the library reads with
//!    the Swift runtime's own `swift_EnumCaseName`. The view type alone can't tell the cases apart:
//!    SwiftUI keeps one `_ConditionalContent` of every destination the `switch` names.
//! 3. [`Source::Content`]: the first of the app's own types in what a SwiftUI hosting controller
//!    shows (its generic argument, or the type an `AnyView`'s storage boxes): `Playground.ContentView`
//!    for the root, `Playground.ErrorTrackingDemo` for a pushed destination.
//! 4. [`Source::Tab`]: a `TabView`'s tab, which SwiftUI hosts with no type of the app's in its name:
//!    the tab's own type from the root view's `body` type (`TabView<_, TupleView<(A, B, …)>>`, the
//!    tab at its index), else the root's key and the index.
//! 5. [`Source::Inherited`]: a `NavigationStack`'s root, whose content SwiftUI keeps as a list
//!    with no type: the screen of whatever holds the stack (the tab).
//! 6. [`Source::Title`]: a SwiftUI controller none of the above names (Settings' panes on iOS 27, a
//!    SwiftUI `List` pushed from a value): the holder's key and the title, marked `stable: false`
//!    because titles are localized.
//! 7. [`Source::Class`]: a UIKit controller's class, module included (KVO's `NSKVONotifying_`
//!    subclass named as the class it observes); a bare UIKit class (`UIViewController`) adds its nib
//!    or storyboard and restoration identifier. A private class (`Module.(Name in _HASH)`, a
//!    stand-in such as Settings' split view proxy) is never a screen: its discriminator changes with
//!    each build.
//!
//! The report is bounded: past a size cap the library stops appending and writes one `full` line,
//! which [`Reader::truncated`] reports. A reader that tails the file may meet a half-written last
//! line or a damaged one; [`Reader::read_all`] skips them and counts the damaged ([`Reader::skipped`]).
//!
//! The library already folds the appearances of one transition into one line, and writes nothing
//! when a read equals the last; [`Reader::feed`] also drops a reading whose keys equal the last
//! one's (a title that changed on the same screen), so one transition is one reading.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::sdk_channel::Typed;

/// The report format the library writes and this reads (`hello`'s `v`).
pub const VERSION: u32 = 1;
/// The directory under an app's `TMPDIR` the library writes to.
pub const DIR: &str = "simee-nav";
/// What a reading's navigation event says produced it (`nav_graph`'s node `source`).
pub const EVENT_SOURCE: &str = "navreader";

/// Modules that are Apple's: their types are never the app's screen.
const FRAMEWORK_MODULES: &[&str] =
    &["Swift", "SwiftUI", "SwiftUICore", "UIKit", "Foundation", "Combine", "Observation", "_Concurrency", "CoreGraphics", "CoreFoundation"];

/// The prefix of the subclass Key-Value Observing makes of an observed object's class.
const KVO_PREFIX: &str = "NSKVONotifying_";

/// UIKit's containers: they hold screens and are never one.
const CONTAINERS: &[&str] = &["NavigationController", "TabBarController", "SplitViewController", "PageViewController"];

/// One line of the library's report.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Line {
    /// Written once, at load: the report's version and the Swift modules of the app's own images.
    Hello {
        v: u32,
        #[serde(default)]
        executable: String,
        #[serde(default)]
        modules: Vec<String>,
    },
    /// A root view type's `View.Body`, demangled, written once per type.
    Body {
        #[serde(rename = "type")]
        ty: String,
        body: String,
    },
    /// The front window's controller tree after a change.
    State {
        seq: u64,
        /// The device's uptime clock, seconds.
        t: f64,
        /// How long the read took on the app's main thread.
        #[serde(default)]
        read_us: Option<f64>,
        root: Box<Node>,
    },
    /// The last line a report gets: the library stopped appending at its size cap.
    Full {
        #[serde(default)]
        bytes: u64,
    },
}

/// One view controller's own fields.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Controller {
    /// Its class, a Swift name demangled (`Module.Type<Args>`).
    pub class: String,
    /// What a SwiftUI hosting controller of `AnyView` shows: the type its storage boxes.
    #[serde(default)]
    pub content: Option<String>,
    /// The enum case of the value a `navigationDestination(for:)` destination was pushed with.
    #[serde(default)]
    pub value_case: Option<String>,
    #[serde(default)]
    pub nib: Option<String>,
    #[serde(default)]
    pub storyboard: Option<String>,
    #[serde(default)]
    pub restoration_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub nav_title: Option<String>,
    #[serde(default)]
    pub tab_title: Option<String>,
}

impl Controller {
    /// The name people see: the navigation title, else the title, else the tab's title.
    fn name(&self) -> Option<String> {
        self.nav_title.clone().or_else(|| self.title.clone()).or_else(|| self.tab_title.clone())
    }

    fn is_container(&self) -> bool {
        let base = self.class.split('<').next().unwrap_or_default();
        CONTAINERS.iter().any(|c| base.ends_with(c))
    }
}

/// A controller in the tree, with what it shows inside it (`next`) and over it (`presented`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Node {
    /// `root`, `tab` (`index` of `count`), `top` (a stack's top, `index` its depth), `column`,
    /// `child` or `presented`.
    pub role: String,
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub count: Option<i64>,
    #[serde(flatten)]
    pub controller: Controller,
    /// A presented controller's presentation: `page_sheet`, `full_screen`, `alert`, …
    #[serde(default)]
    pub style: Option<String>,
    /// A navigation controller's stack, bottom first.
    #[serde(default)]
    pub stack: Option<Vec<Controller>>,
    #[serde(default)]
    pub next: Vec<Node>,
    #[serde(default)]
    pub presented: Option<Box<Node>>,
}

/// Where a screen's key came from, strongest first (the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Value,
    Content,
    Tab,
    Inherited,
    Class,
    Presentation,
    Title,
}

/// One screen.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Screen {
    /// The same in every language and run, unless `stable` is false.
    pub key: String,
    /// For people: a title, localized.
    pub name: Option<String>,
    pub source: Source,
    /// False when the key holds a title (`Source::Title`).
    pub stable: bool,
    /// The controller's class.
    pub class: String,
}

/// What a tab bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Tab {
    pub index: i64,
    pub count: i64,
}

/// A screen presented over another.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Presented {
    /// UIKit's presentation style (`page_sheet`, `form_sheet`, `full_screen`, …), or `alert` or
    /// `action_sheet`.
    pub style: Option<String>,
    /// The screen under it.
    pub over: Screen,
}

/// The screen showing after one change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reading {
    pub seq: u64,
    /// The device's uptime clock, seconds.
    pub t: f64,
    pub screen: Screen,
    /// The navigation stack that holds `screen`, bottom first (its last entry is `screen`); empty
    /// when no stack holds it.
    pub stack: Vec<Screen>,
    /// The selected tab under `screen`, when a tab bar holds it.
    pub tab: Option<Tab>,
    pub presented: Option<Presented>,
    pub read_us: Option<f64>,
}

impl Reading {
    /// Every key in the reading, for telling one screen from the next.
    fn keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.stack.iter().map(|s| s.key.as_str()).collect();
        keys.push(&self.screen.key);
        if let Some(p) = &self.presented {
            keys.push(&p.over.key);
        }
        keys
    }

    /// This reading as a navigation event `nav_graph::Graph::apply` takes: the key is the
    /// destination, the name and source go in the metadata. `timestamp` is Unix ms.
    pub fn to_navigation(&self, app: &str, timestamp: i64) -> Typed {
        let mut metadata = BTreeMap::new();
        if let Some(name) = &self.screen.name {
            metadata.insert("name".to_owned(), name.clone());
        }
        metadata.insert(
            "key_source".to_owned(),
            serde_json::to_value(self.screen.source).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
        );
        metadata.insert("stable".to_owned(), self.screen.stable.to_string());
        if let Some(p) = &self.presented {
            metadata.insert("presented".to_owned(), p.style.clone().unwrap_or_else(|| "modal".to_owned()));
        }
        Typed::Navigation {
            timestamp,
            application_id: Some(app.to_owned()),
            destination: self.screen.key.clone(),
            source: EVENT_SOURCE.to_owned(),
            arguments: None,
            metadata: Some(metadata),
        }
    }
}

/// Reads one app's report, line by line.
#[derive(Debug, Default)]
pub struct Reader {
    modules: Vec<String>,
    bodies: BTreeMap<String, String>,
    last: Option<Vec<String>>,
    skipped: usize,
    truncated: bool,
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    /// The app's own Swift modules, from the report's `hello`.
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// How many damaged lines [`Reader::read_all`] has skipped.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// Whether the report ended with the library's size-cap marker: later screens are not in it.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    fn parse(line: &str) -> Result<Option<Line>, String> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(None);
        }
        serde_json::from_str(line).map(Some).map_err(|e| format!("not a navigation reader line ({e}): {}", clip(line)))
    }

    /// Takes one line; answers a reading when it is a new screen. A blank line is nothing; a line
    /// that isn't the report's, or a report of another version, is an error.
    pub fn feed(&mut self, line: &str) -> Result<Option<Reading>, String> {
        match Self::parse(line)? {
            Some(parsed) => self.apply(parsed),
            None => Ok(None),
        }
    }

    fn apply(&mut self, parsed: Line) -> Result<Option<Reading>, String> {
        match parsed {
            Line::Hello { v, modules, .. } => {
                if v != VERSION {
                    return Err(format!(
                        "the app's navigation reader writes version {v} and this simee reads {VERSION}: launch the app again with nav_reader"
                    ));
                }
                // A `hello` starts a process's report: nothing from an earlier one carries over.
                *self = Self { modules, skipped: self.skipped, ..Self::default() };
                Ok(None)
            }
            Line::Body { ty, body } => {
                self.bodies.insert(ty, body);
                Ok(None)
            }
            Line::State { seq, t, read_us, root } => {
                let reading = self.read(seq, t, read_us, &root);
                let keys: Vec<String> = reading.keys().into_iter().map(str::to_owned).collect();
                if self.last.as_ref() == Some(&keys) {
                    return Ok(None);
                }
                self.last = Some(keys);
                Ok(Some(reading))
            }
            Line::Full { .. } => {
                self.truncated = true;
                Ok(None)
            }
        }
    }

    /// Every new screen in a whole report. A final line with no trailing newline is a write in
    /// progress (or an app killed mid-write) and is skipped; a malformed line before it is skipped
    /// and counted ([`Reader::skipped`]). Only a report of another version is an error.
    pub fn read_all(&mut self, text: &str) -> Result<Vec<Reading>, String> {
        let complete = text.rfind('\n').map_or(0, |i| i + 1);
        let mut out = Vec::new();
        for line in text[..complete].lines() {
            match Self::parse(line) {
                Ok(Some(parsed)) => out.extend(self.apply(parsed)?),
                Ok(None) => {}
                Err(_) => self.skipped += 1,
            }
        }
        Ok(out)
    }

    fn read(&self, seq: u64, t: f64, read_us: Option<f64>, root: &Node) -> Reading {
        let mut walk = Walk::default();
        self.walk(root, None, &mut walk);
        let mut reading = Reading {
            seq,
            t,
            screen: walk.screen.clone().unwrap_or_else(|| unknown(root)),
            stack: walk.stack,
            tab: walk.tab,
            presented: None,
            read_us,
        };
        let mut next = walk.presented;
        // A presentation can present another (a sheet showing an alert): the last is the screen.
        while let Some((node, over)) = next {
            let over = over.unwrap_or_else(|| reading.screen.clone());
            let mut top = Walk::default();
            self.walk(node, Some(over.clone()), &mut top);
            reading.screen = top.screen.unwrap_or_else(|| unknown(node));
            reading.stack = top.stack;
            reading.presented = Some(Presented { style: node.style.clone(), over });
            next = top.presented;
        }
        reading
    }

    /// Down the visible chain: each node that is a screen becomes the current one; the last
    /// child of each container is followed; the first presentation met is kept for after.
    fn walk<'n>(&self, node: &'n Node, holder: Option<Screen>, w: &mut Walk<'n>) {
        let me = self.identify(&node.controller, node, holder.as_ref()).or(holder);
        if node.role == "tab"
            && let (Some(index), Some(count)) = (node.index, node.count)
        {
            w.tab = Some(Tab { index, count });
        }
        if let Some(stack) = &node.stack {
            w.stack = stack
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let entry = Node {
                        role: "top".into(),
                        index: Some(i as i64),
                        count: None,
                        controller: c.clone(),
                        style: None,
                        stack: None,
                        next: Vec::new(),
                        presented: None,
                    };
                    self.identify(c, &entry, me.as_ref()).or_else(|| me.clone()).unwrap_or_else(|| unknown(&entry))
                })
                .collect();
        }
        if w.presented.is_none()
            && let Some(p) = &node.presented
        {
            w.presented = Some((p, None));
        }
        match node.next.last() {
            Some(next) => self.walk(next, me, w),
            None => w.screen = me,
        }
        if let Some((_, over @ None)) = &mut w.presented {
            *over = w.screen.clone();
        }
    }

    /// The screen one controller is, or None for a container.
    fn identify(&self, c: &Controller, node: &Node, holder: Option<&Screen>) -> Option<Screen> {
        if c.is_container() {
            return None;
        }
        let screen = |key: String, source: Source| {
            Some(Screen { key, name: c.name(), source, stable: source != Source::Title, class: c.class.clone() })
        };
        if matches!(node.style.as_deref(), Some("alert" | "action_sheet")) {
            let kind = node.style.as_deref().unwrap_or_default();
            let over = holder.map_or_else(String::new, |h| format!("{}>", h.key));
            return screen(format!("{over}{kind}"), Source::Presentation);
        }
        let swiftui = c.class.starts_with("SwiftUI.");
        // What the controller shows: an AnyView's boxed type, else its own generic arguments.
        let shown = c.content.as_deref().unwrap_or(&c.class);
        if let Some(value) = pushed_value(shown) {
            let key = match &c.value_case {
                Some(case) => format!("{value}.{case}"),
                None => value.to_owned(),
            };
            return screen(key, Source::Value);
        }
        if let Some(ty) = self.app_types(shown).into_iter().next() {
            return screen(ty.to_owned(), Source::Content);
        }
        if swiftui && node.role == "tab" && c.class.contains("TabHostingController") {
            let index = node.index.unwrap_or_default();
            return match self.tab_type(index) {
                Some(ty) => screen(ty, Source::Tab),
                None => screen(format!("{}#tab{index}", holder.map_or("", |h| h.key.as_str())), Source::Tab),
            };
        }
        if swiftui {
            // A stack's root: its content is a list with no type; the holder (a tab) is the screen.
            if node.role == "top"
                && node.index == Some(0)
                && let Some(h) = holder
            {
                return Some(Screen {
                    name: c.name().or_else(|| h.name.clone()),
                    source: Source::Inherited,
                    class: c.class.clone(),
                    ..h.clone()
                });
            }
            let title = c.name()?;
            let over = holder.map_or_else(String::new, |h| format!("{}>", h.key));
            return screen(format!("{over}{title}"), Source::Title);
        }
        let class = c.class.strip_prefix(KVO_PREFIX).unwrap_or(&c.class);
        if class.contains(" in _") {
            return None;
        }
        let base = class.split('<').next().unwrap_or_default();
        let bare_uikit = base.starts_with("UI") && !base.contains('.');
        let mut key = class.to_owned();
        if bare_uikit {
            if let Some(nib) = c.nib.as_deref().filter(|_| c.storyboard.is_none()) {
                key = format!("{key}@{nib}");
            }
            if let Some(sb) = &c.storyboard {
                key = format!("{key}@{sb}");
            }
            if let Some(r) = &c.restoration_id {
                key = format!("{key}#{r}");
            }
        }
        screen(key, Source::Class)
    }

    /// The app's own types in a demangled type, in order: the report's modules first; when none of
    /// them is there, any module that isn't Apple's.
    fn app_types<'a>(&self, ty: &'a str) -> Vec<&'a str> {
        let tokens: Vec<&str> = ty
            .split(['<', '>', ',', ' ', '(', ')', '{', '}', '[', ']', ':'])
            .filter(|t| t.contains('.') && !t.contains('$') && !t.starts_with('.') && !t.ends_with('.'))
            .collect();
        let module = |t: &str| t.split('.').next().unwrap_or_default().to_owned();
        let own: Vec<&str> = tokens.iter().copied().filter(|t| self.modules.contains(&module(t))).collect();
        if !own.is_empty() {
            return own;
        }
        tokens.into_iter().filter(|t| !FRAMEWORK_MODULES.contains(&module(t).as_str()) && !t.starts_with('_')).collect()
    }

    /// The app type of the tab at `index` of the first `TabView` a root body declares.
    fn tab_type(&self, index: i64) -> Option<String> {
        let index = usize::try_from(index).ok()?;
        self.bodies.values().find_map(|body| {
            let tabs = tab_view_elements(body)?;
            let element = tabs.get(index)?;
            self.app_types(element).first().map(|t| (*t).to_owned())
        })
    }
}

#[derive(Default)]
struct Walk<'n> {
    screen: Option<Screen>,
    stack: Vec<Screen>,
    tab: Option<Tab>,
    /// The first presentation on the chain, and the screen under it once known.
    presented: Option<(&'n Node, Option<Screen>)>,
}

/// A screen for a tree with nothing to name: its class.
fn unknown(node: &Node) -> Screen {
    let c = &node.controller;
    Screen { key: c.class.clone(), name: c.name(), source: Source::Class, stable: true, class: c.class.clone() }
}

fn clip(s: &str) -> &str {
    match s.char_indices().nth(120) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The value type of a destination SwiftUI pushed for a value (`ParameterizedLazyView<Value, _>`),
/// when it is one plain `Module.Name`.
fn pushed_value(ty: &str) -> Option<&str> {
    const LAZY: &str = "SwiftUI.ParameterizedLazyView<";
    let start = ty.find(LAZY)? + LAZY.len();
    let value = ty[start..].split(',').next()?.trim();
    (value.contains('.') && !value.contains(['<', '(', ' '])).then_some(value)
}

/// The tabs of the first `SwiftUI.TabView<Selection, Content>` in a type: Content's tuple
/// elements (`TupleView<(A, B)>`, or a parameter pack's `Pack{A, B}`), or Content alone.
pub fn tab_view_elements(ty: &str) -> Option<Vec<&str>> {
    const TAB_VIEW: &str = "SwiftUI.TabView<";
    let start = ty.find(TAB_VIEW)? + TAB_VIEW.len();
    let args = top_level(ty, start, '>')?;
    let content = *args.get(1)?;
    for (open, close) in [("SwiftUI.TupleView<(", ')'), ("Pack{", '}')] {
        if let Some(at) = content.find(open) {
            // Only the content's own tuple, not one nested in a tab.
            if content[..at].matches('<').count() <= 2 {
                return top_level(content, at + open.len(), close);
            }
        }
    }
    Some(vec![content])
}

/// The comma-separated items from `start` up to the bracket that closes it (`close`), split at
/// depth zero; None when it never closes.
fn top_level(s: &str, start: usize, close: char) -> Option<Vec<&str>> {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut from = start;
    for (i, ch) in s[start..].char_indices() {
        let at = start + i;
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' if depth == 0 => {
                if ch != close {
                    return None;
                }
                items.push(s[from..at].trim());
                return Some(items);
            }
            '>' | ')' | '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                items.push(s[from..at].trim());
                from = at + 1;
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
#[path = "ios_screen/tests.rs"]
mod tests;
