//! The screens of a recording (#5476): what each step left on the screen, kept in a folder beside the
//! plan, and how a later run's screen differs from it. Pure: `sim-api` reads the device and the files.
//!
//! - A screen is its elements by role, identifier and text ([`Element`]), never pixels or positions. The
//!   status bar, the navigation bar and the keyboard are left out, as they come and go on one screen.
//! - [`Rule`]s name what changes on its own. A rule takes an element's text out of the comparison on
//!   both sides (the element must still be there), or the whole element with `element: true`.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::diff::tree::ident;

/// The file that holds [`Screens`] in a recording's folder.
pub const FILE: &str = "screens.json";
pub const VERSION: u32 = 1;

/// Stands for a text a rule leaves out.
const ANY: &str = "*";
/// How many differences a message names.
const NAMED: usize = 3;
/// Window kinds that come and go on one screen.
const TRANSIENT: [&str; 3] = ["system", "status_bar", "keyboard"];

/// One element as a person or a test names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What it holds, when that isn't its text: a field's content, a slider's position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

impl Element {
    /// How a message names it: the button "Pay" (`checkout`).
    fn named(&self) -> String {
        let mut s = format!("the {}", self.role);
        if let Some(t) = self.text.as_ref().or(self.value.as_ref()) {
            s.push_str(&format!(" \"{t}\""));
        }
        if let Some(id) = &self.id {
            s.push_str(&format!(" (`{id}`)"));
        }
        s
    }
}

/// What a step left on the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    /// The step's number in the plan, from 1.
    pub step: usize,
    /// The step's tool, so a plan that was edited since isn't compared with another step's screen.
    pub tool: String,
    /// The windows on it, each as its kind and app.
    #[serde(default)]
    pub windows: Vec<String>,
    pub elements: Vec<Element>,
    /// Its picture, a file in the same folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
}

/// What the comparison leaves out: every key given has to match.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// A regular expression for the whole of the text or the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Leave out the element, not only its text: it may come and go.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub element: bool,
}

/// A recording's screens, as [`FILE`] holds them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screens {
    pub version: u32,
    /// `android`, `ios`...: a screen of one platform is never another's.
    pub platform: String,
    #[serde(default)]
    pub ignore: Vec<Rule>,
    pub steps: Vec<Screen>,
}

impl Screens {
    pub fn new(platform: &str) -> Self {
        Screens { version: VERSION, platform: platform.to_owned(), ignore: Vec::new(), steps: Vec::new() }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let s: Screens = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if s.version != VERSION {
            return Err(format!("it is version {}, and this simee reads version {VERSION}", s.version));
        }
        s.rules()?;
        Ok(s)
    }

    /// The screen kept for a step (from 1).
    pub fn step(&self, n: usize) -> Option<&Screen> {
        self.steps.iter().find(|s| s.step == n)
    }

    /// Keeps a screen, in place of an earlier one of its step.
    pub fn keep(&mut self, screen: Screen) {
        self.steps.retain(|s| s.step != screen.step);
        let at = self.steps.partition_point(|s| s.step < screen.step);
        self.steps.insert(at, screen);
    }

    /// Whether these are the screens of a plan with these tools, in order; else what to do about it.
    pub fn fits(&self, tools: &[&str]) -> Result<(), String> {
        if self.steps.is_empty() {
            return Err("it holds no screen, so there is nothing to compare".into());
        }
        for s in &self.steps {
            match s.step.checked_sub(1).and_then(|i| tools.get(i)) {
                Some(t) if *t == s.tool => {}
                Some(t) => {
                    return Err(format!(
                        "step {} was `{}` when it was recorded and is `{t}` in the plan: write the screens again",
                        s.step, s.tool
                    ));
                }
                None => {
                    return Err(format!(
                        "it has a screen for step {} and the plan has {} steps: write the screens again",
                        s.step,
                        tools.len()
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn rules(&self) -> Result<Rules, String> {
        let one = |(i, r): (usize, &Rule)| {
            if r.id.is_none() && r.role.is_none() && r.text.is_none() {
                return Err(format!("`ignore` rule {} names no `id`, `role` or `text`, so it would leave out everything", i + 1));
            }
            let text = r.text.as_ref().map(|t| Regex::new(&format!("^(?:{t})$"))).transpose();
            Ok((r.clone(), text.map_err(|e| format!("`ignore` rule {}: `text` is no regular expression: {e}", i + 1))?))
        };
        self.ignore.iter().enumerate().map(one).collect::<Result<_, _>>().map(Rules)
    }
}

/// [`Rule`]s ready to use.
#[derive(Debug, Default)]
pub struct Rules(Vec<(Rule, Option<Regex>)>);

impl Rules {
    /// The element as it is compared, or `None` when it isn't.
    fn apply(&self, e: &Element) -> Option<Element> {
        let mut out = e.clone();
        for (r, text) in &self.0 {
            let hit = |t: &Option<String>| text.as_ref().is_none_or(|re| t.as_deref().is_some_and(|t| re.is_match(t)));
            if r.id.as_ref().is_some_and(|id| Some(id) != e.id.as_ref()) || r.role.as_ref().is_some_and(|role| *role != e.role) {
                continue;
            }
            let (in_text, in_value) = (hit(&e.text), hit(&e.value));
            if !in_text && !in_value {
                continue;
            }
            if r.element {
                return None;
            }
            for (slot, hit) in [(&mut out.text, in_text), (&mut out.value, in_value)] {
                // An id's text may be missing now and there later: both read as left out.
                if hit {
                    *slot = Some(ANY.to_owned());
                }
            }
        }
        Some(out)
    }
}

fn filled(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.trim().is_empty())
}

/// The screen a frame shows after a step (from 1), each text passed through `redact`.
pub fn read(step: usize, tool: &str, frame: &ObserveFrame, redact: &dyn Fn(&str) -> String) -> Screen {
    let mut out = Screen { step, tool: tool.to_owned(), ..Screen::default() };
    for w in frame.windows.iter().filter(|w| !TRANSIENT.contains(&w.kind.as_str())) {
        out.windows.push(match &w.app {
            Some(app) => format!("{} {app}", w.kind),
            None => w.kind.clone(),
        });
        let Some(root) = &w.root else { continue };
        let on_screen = |n: &Node| {
            n.visible
                && n.bounds.is_none_or(|b| {
                    b.width > 0
                        && b.height > 0
                        && b.x < w.bounds.x + w.bounds.width
                        && b.y < w.bounds.y + w.bounds.height
                        && b.x + b.width > w.bounds.x
                        && b.y + b.height > w.bounds.y
                })
        };
        for n in root.walk().into_iter().filter(|n| on_screen(n)) {
            let (id, text) = (ident(n), filled(&n.label));
            let value = filled(&n.value).filter(|v| Some(*v) != text);
            if id.is_none() && text.is_none() && value.is_none() && !n.role.is_control() {
                continue;
            }
            out.elements.push(Element {
                role: n.role.as_str().to_owned(),
                id: id.map(str::to_owned),
                text: text.map(redact),
                value: value.map(redact),
                checked: n.checked,
                disabled: n.enabled == Some(false),
            });
        }
    }
    out.windows.sort();
    out
}

/// An element that is there on both sides and isn't the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Changed {
    pub expected: Element,
    pub found: Element,
}

/// How a screen differs from the recorded one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Divergence {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows_missing: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows_unexpected: Vec<String>,
    pub missing: Vec<Element>,
    pub unexpected: Vec<Element>,
    pub changed: Vec<Changed>,
}

impl Divergence {
    pub fn is_empty(&self) -> bool {
        *self == Divergence::default()
    }

    /// What was expected and what was there, the first few differences by name.
    pub fn message(&self) -> String {
        let mut all: Vec<String> = Vec::new();
        all.extend(self.windows_missing.iter().map(|w| format!("the window `{w}` isn't there")));
        all.extend(self.windows_unexpected.iter().map(|w| format!("the window `{w}` wasn't in the recording")));
        all.extend(self.changed.iter().map(|c| format!("expected {}, found {}", state(&c.expected), state(&c.found))));
        all.extend(self.missing.iter().map(|e| format!("{} isn't there", e.named())));
        all.extend(self.unexpected.iter().map(|e| format!("{} wasn't in the recording", e.named())));
        let more = all.len().saturating_sub(NAMED);
        all.truncate(NAMED);
        let mut s = all.join("; ");
        if more > 0 {
            s.push_str(&format!("; and {more} more"));
        }
        s
    }
}

/// An element with what a change can be in: its value, its check mark, whether it is enabled.
fn state(e: &Element) -> String {
    let mut s = e.named();
    if let (Some(v), Some(_)) = (&e.value, &e.text) {
        s.push_str(&format!(" holding \"{v}\""));
    }
    if let Some(c) = e.checked {
        s.push_str(if c { ", checked" } else { ", not checked" });
    }
    if e.disabled {
        s.push_str(", disabled");
    }
    s
}

/// The items of `a` that `b` lacks and those of `b` that `a` lacks, counting repeats, each in its order.
fn apart<T: Ord + Clone>(a: &[T], b: &[T]) -> (Vec<T>, Vec<T>) {
    fn lacking<T: Ord + Clone>(side: &[T], other: &[T]) -> Vec<T> {
        let mut left: BTreeMap<&T, usize> = BTreeMap::new();
        other.iter().for_each(|x| *left.entry(x).or_default() += 1);
        let unpaired = |x: &&T| match left.get_mut(*x) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        };
        side.iter().filter(unpaired).cloned().collect()
    }
    (lacking(a, b), lacking(b, a))
}

/// How `found` differs from `expected` under the rules; empty when it is the same screen.
pub fn compare(expected: &Screen, found: &Screen, rules: &Rules) -> Divergence {
    let seen = |s: &Screen| s.elements.iter().filter_map(|e| rules.apply(e)).collect::<Vec<_>>();
    let (windows_missing, windows_unexpected) = apart(&expected.windows, &found.windows);
    let (missing, mut unexpected) = apart(&seen(expected), &seen(found));
    let mut out = Divergence { windows_missing, windows_unexpected, ..Divergence::default() };
    for e in missing {
        // The same id and role, or, with no id, the same role and text: one element that changed.
        let same = |f: &Element| f.role == e.role && f.id == e.id && (e.id.is_some() || f.text == e.text);
        match unexpected.iter().position(same) {
            Some(i) => out.changed.push(Changed { found: unexpected.remove(i), expected: e }),
            None => out.missing.push(e),
        }
    }
    out.unexpected = unexpected;
    out
}

#[cfg(test)]
#[path = "screens_tests.rs"]
mod tests;
