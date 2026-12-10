//! Same-screen score (#3044): do two observe frames show the same screen, whatever data is on it?
//!
//! A run asks this to tell "same screen, different data" (a list scrolled, a counter ticked) from
//! "different screen" (a dialog opened, another activity). The windows come from [`tree`]'s
//! pairing, by kind and app; then three signals, each 0 to 1, combine by weight:
//!
//! - **windows**: the share of the app windows both frames hold (system bars and the keyboard
//!   don't count: they come and go on one screen);
//! - **context**: the view controller (iOS) of the focused window, else its title, when both
//!   frames name one. Android's observe frames carry no activity today, only the window title (the
//!   activity's label), so two activities that share a title are told apart by their controls
//!   alone; a node's `activity` native field is read if a reader ever fills it;
//! - **controls**: the Jaccard overlap of the interactive nodes' identifiers and roles, as sets,
//!   so a list scrolled past other rows of the same kind still matches. Text is ignored unless
//!   [`Options::keep_text`] adds each control's and heading's text to its key.
//!
//! A different platform, a different focused window among the app's own (a dialog on top; the
//! keyboard and system windows taking focus don't count) or a different activity or
//! view controller is never the same screen.
//! Pure logic over [`ObserveFrame`]; it needs no device.

use std::collections::BTreeSet;

use serde::Serialize;

use sim_a11y::Role;
use sim_a11y::wire::{Node, ObserveFrame, Window};

use super::tree::{self, ident};

/// The score at or above which two frames are the same screen.
pub const DEFAULT_THRESHOLD: f64 = 0.75;
const WEIGHT_WINDOWS: f64 = 0.3;
const WEIGHT_CONTEXT: f64 = 0.2;
const WEIGHT_CONTROLS: f64 = 0.5;
/// Window kinds that come and go on one screen.
const TRANSIENT: [&str; 3] = ["system", "status_bar", "keyboard"];
/// Actions that make a node something a person operates, besides its role.
const OPERATED: [&str; 6] = ["click", "long_click", "press", "tap", "set_text", "toggle"];

#[derive(Clone, Debug)]
pub struct Options {
    /// Count the text of controls and headings: "same screen, same data".
    pub keep_text: bool,
    /// The score at or above which the frames are the same screen.
    pub threshold: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self { keep_text: false, threshold: DEFAULT_THRESHOLD }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScreenDiff {
    pub same: bool,
    /// 0 (nothing alike) to 1 (the same screen).
    pub score: f64,
    /// Why the frames differ, one line each; empty when they are the same.
    pub reasons: Vec<String>,
}

/// Scores whether `a` and `b` show the same screen.
pub fn screen(a: &ObserveFrame, b: &ObserveFrame, opts: &Options) -> ScreenDiff {
    if a.platform != b.platform {
        return ScreenDiff { same: false, score: 0.0, reasons: vec![format!("platform differs: {} against {}", a.platform, b.platform)] };
    }
    let mut reasons = Vec::new();
    let mut parts: Vec<(f64, f64)> = Vec::new();
    let mut other_screen = false;

    let diff = tree::tree(a, b);
    let counted = |kind: &str| !TRANSIENT.contains(&kind);
    let matched = diff.windows.iter().filter(|w| counted(&w.kind)).count();
    let added: Vec<_> = diff.windows_added.iter().filter(|w| counted(&w.kind)).collect();
    let missing: Vec<_> = diff.windows_missing.iter().filter(|w| counted(&w.kind)).collect();
    let total = matched + added.len() + missing.len();
    if total > 0 {
        parts.push((WEIGHT_WINDOWS, matched as f64 / total as f64));
    }
    for w in &added {
        reasons.push(format!("window opened: {}", describe(&w.kind, w.app.as_deref(), w.title.as_deref())));
    }
    for w in &missing {
        reasons.push(format!("window closed: {}", describe(&w.kind, w.app.as_deref(), w.title.as_deref())));
    }
    // Focus is judged among the counted windows only: the keyboard or a system window taking it is
    // not another screen (`tree`'s own focus compares every window).
    let top = |f: &ObserveFrame| main_window(f).map(|w| (w.kind.clone(), w.app.clone()));
    let focus_moved = top(a) != top(b);
    if focus_moved {
        let name = |f: &ObserveFrame| main_window(f).map_or("none".to_owned(), |w| describe(&w.kind, w.app.as_deref(), w.title.as_deref()));
        reasons.push(format!("focused window differs: {} against {}", name(a), name(b)));
    }

    if let (Some(x), Some(y)) = (context(a), context(b)) {
        if x != y {
            reasons.push(format!("screen differs: {x} against {y}"));
            other_screen = true;
        }
        parts.push((WEIGHT_CONTEXT, f64::from(u8::from(x == y))));
    }

    let (ka, kb) = (controls(a, opts.keep_text), controls(b, opts.keep_text));
    let union = ka.union(&kb).count();
    if union > 0 {
        let shared = ka.intersection(&kb).count();
        parts.push((WEIGHT_CONTROLS, shared as f64 / union as f64));
        let added = kb.difference(&ka).count();
        let gone = ka.difference(&kb).count();
        if added + gone > 0 && shared as f64 / (union as f64) < opts.threshold {
            reasons.push(format!("interactive elements differ: {added} new, {gone} gone, {shared} in common"));
        }
    }

    let weight: f64 = parts.iter().map(|p| p.0).sum();
    // Nothing to compare (two empty frames) is the same: there is no evidence of a difference.
    let score = if weight > 0.0 { parts.iter().map(|p| p.0 * p.1).sum::<f64>() / weight } else { 1.0 };
    let same = score >= opts.threshold && !focus_moved && !other_screen;
    if same {
        reasons.clear();
    } else if reasons.is_empty() {
        reasons.push(format!("score {score:.2} is under {:.2}", opts.threshold));
    }
    ScreenDiff { same, score, reasons }
}

fn describe(kind: &str, app: Option<&str>, title: Option<&str>) -> String {
    let mut s = kind.to_owned();
    if let Some(app) = app {
        s.push(' ');
        s.push_str(app);
    }
    if let Some(t) = title {
        s.push_str(&format!(" \"{t}\""));
    }
    s
}

/// The focused window, else the first that is not transient.
fn main_window(f: &ObserveFrame) -> Option<&Window> {
    f.windows
        .iter()
        .find(|w| w.focused && !TRANSIENT.contains(&w.kind.as_str()))
        .or_else(|| f.windows.iter().find(|w| !TRANSIENT.contains(&w.kind.as_str())))
}

/// What names the screen: the activity or view controller a node carries, else the window title.
fn context(f: &ObserveFrame) -> Option<String> {
    let w = main_window(f)?;
    let from_nodes = w.root.as_ref().and_then(|root| {
        root.walk().into_iter().find_map(|n| {
            ["activity", "view_controller"]
                .iter()
                .find_map(|k| n.native.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned))
        })
    });
    from_nodes.or_else(|| w.title.clone().filter(|t| !t.is_empty()))
}

fn operated(n: &Node) -> bool {
    n.role.is_control() || n.actions.iter().any(|a| OPERATED.contains(&a.as_str()))
}

/// The keys of the interactive nodes (and headings, when text is kept) of the non-transient
/// windows: role and identifier, plus the text if kept.
fn controls(f: &ObserveFrame, keep_text: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for w in f.windows.iter().filter(|w| !TRANSIENT.contains(&w.kind.as_str())) {
        let Some(root) = &w.root else { continue };
        for n in root.walk() {
            if !operated(n) && !(keep_text && n.role == Role::Heading) {
                continue;
            }
            let mut key = format!("{}:{}", n.role.as_str(), ident(n).unwrap_or(""));
            if keep_text {
                let text = n.label.as_deref().filter(|s| !s.is_empty()).or(n.value.as_deref()).unwrap_or("");
                key.push(':');
                key.push_str(text);
            }
            out.insert(key);
        }
    }
    out
}

#[cfg(test)]
mod tests;
