//! The navigation graph (#3343): screens and transitions built from the SDK's `navigation` events.
//!
//! [`Graph::apply`] takes a decoded [`Typed::Navigation`] (#3322's `sdk_channel`) and keeps one
//! node per screen, one edge per (from, to, kind) with a count and the last time seen, and the
//! current screen. Pure: no clock and no I/O, since every event carries its own `timestamp`.
//!
//! **Screen keys.** [`template`] turns a destination into the node's key: the query, fragment and
//! a SwiftUI-style `(...)` argument list are cut, and a numeric path segment becomes `{id}` and a
//! UUID segment `{uuid}`, so `/item/42` and `/item/43` are one node. The event's argument values
//! are dropped; only their names are kept on the node.
//!
//! **Back.** A transition is [`Kind::Back`] when the event's metadata says so (`action`,
//! `direction` or `navigationType` of `back`, `pop`, `up` or `popBackStack`), or when it returns
//! to the screen beneath the current one on the graph's back stack. Anything else is
//! [`Kind::Forward`]. A forward move to the screen below the current one (A to B to A by a button)
//! reads as back; the stack can't tell the two apart.
//!
//! **Layout.** [`Graph::layout`] is layered and deterministic: a node's row is its breadth-first
//! distance over forward edges from the roots (nodes nothing leads to, else the smallest key),
//! columns within a row follow the mean column of their predecessors, ties by key. One cell per
//! node, so nodes never overlap.
//!
//! **Files.** [`Graph::to_json`] / [`Graph::parse`] are the form kept per app at
//! `<state dir>/nav/<bundle>.json`; [`Graph::merge`] adds a loaded file's counts to this one's.
//! A loaded graph has no current screen and an empty stack: callers call [`Graph::restart`] on a
//! new SDK session or app launch, which keeps the counts and starts the path afresh.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::sdk_channel::{Event, Typed};

/// The file format's version.
pub const VERSION: u32 = 1;

/// Node width, height and the gaps between cells, in the layout's units (points).
pub const NODE_W: i32 = 160;
pub const NODE_H: i32 = 48;
pub const GAP_X: i32 = 40;
pub const GAP_Y: i32 = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Forward,
    Back,
}

/// A screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// The templated destination.
    pub id: String,
    /// The `source` of the first event that reached it (`COMPOSE_NAVIGATION`, `SWIFTUI`, ...).
    pub source: String,
    /// Argument names seen, never values.
    #[serde(default)]
    pub args: BTreeSet<String>,
    pub visits: u64,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// A transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: Kind,
    pub count: u64,
    pub last_seen: i64,
}

/// A node's cell in the layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Placed {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graph {
    pub version: u32,
    /// The app's bundle or application id; empty until an event names one.
    #[serde(default)]
    pub app: String,
    /// The screen the last event reached.
    pub current: Option<String>,
    /// The `timestamp` of the event that set `current`.
    #[serde(default)]
    pub updated: i64,
    pub nodes: BTreeMap<String, Node>,
    /// Sorted by (from, to, kind).
    pub edges: Vec<Edge>,
    /// The screens beneath `current`, oldest first. Not kept in files.
    #[serde(skip)]
    stack: Vec<String>,
}

#[derive(Debug)]
pub enum ParseError {
    Json(serde_json::Error),
    Version(u32),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(e) => write!(f, "navigation graph file: {e}"),
            Self::Version(v) => write!(f, "navigation graph file version {v} is not {VERSION}"),
        }
    }
}

impl std::error::Error for ParseError {}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The node key for a destination: arguments stripped to placeholders.
pub fn template(destination: &str) -> String {
    let d = destination.split(['?', '#']).next().unwrap_or("");
    let d = d.split('(').next().unwrap_or("").trim();
    d.split('/')
        .map(|seg| {
            if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) {
                "{id}"
            } else if is_uuid(seg) {
                "{uuid}"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn says_back(metadata: Option<&BTreeMap<String, String>>) -> bool {
    let Some(m) = metadata else { return false };
    ["action", "direction", "navigationType"]
        .iter()
        .filter_map(|k| m.get(*k))
        .any(|v| matches!(v.to_ascii_lowercase().as_str(), "back" | "pop" | "up" | "popbackstack"))
}

impl Default for Graph {
    fn default() -> Self {
        Self::new("")
    }
}

impl Graph {
    pub fn new(app: &str) -> Self {
        Self {
            version: VERSION,
            app: app.to_owned(),
            current: None,
            updated: 0,
            nodes: BTreeMap::new(),
            edges: Vec::new(),
            stack: Vec::new(),
        }
    }

    /// Fold one SDK event in. Anything but a navigation event is ignored (`false`).
    pub fn apply_event(&mut self, event: &Event) -> bool {
        match event {
            Event::Typed(t) => self.apply(t),
            _ => false,
        }
    }

    /// Fold one typed event in. Anything but a navigation event is ignored (`false`).
    pub fn apply(&mut self, event: &Typed) -> bool {
        let Typed::Navigation { timestamp, application_id, destination, source, arguments, metadata } = event else {
            return false;
        };
        let to = template(destination);
        if to.is_empty() {
            return false;
        }
        if let (true, Some(a)) = (self.app.is_empty(), application_id) {
            self.app.clone_from(a);
        }
        let node = self.nodes.entry(to.clone()).or_insert_with(|| Node {
            id: to.clone(),
            source: source.clone(),
            args: BTreeSet::new(),
            visits: 0,
            first_seen: *timestamp,
            last_seen: *timestamp,
        });
        node.last_seen = node.last_seen.max(*timestamp);
        node.first_seen = node.first_seen.min(*timestamp);
        node.args.extend(arguments.iter().flat_map(|a| a.keys().cloned()));

        let from = self.current.clone();
        if from.as_deref() != Some(&to) {
            node.visits += 1;
            let beneath = self.stack.len().checked_sub(2).map(|i| &self.stack[i]);
            let kind =
                if says_back(metadata.as_ref()) || (beneath == Some(&to) && !self.stack.is_empty()) { Kind::Back } else { Kind::Forward };
            if kind == Kind::Back {
                match self.stack.iter().rposition(|s| *s == to) {
                    Some(i) => self.stack.truncate(i + 1),
                    None => {
                        self.stack.pop();
                        self.stack.push(to.clone());
                    }
                }
            } else {
                self.stack.push(to.clone());
            }
            if let Some(from) = from {
                self.bump_edge(from, to.clone(), kind, 1, *timestamp);
            }
        }
        if *timestamp >= self.updated || self.current.is_none() {
            self.current = Some(to);
            self.updated = *timestamp;
        }
        true
    }

    fn bump_edge(&mut self, from: String, to: String, kind: Kind, count: u64, last_seen: i64) {
        let key = (&from, &to, kind);
        match self.edges.binary_search_by(|e| (&e.from, &e.to, e.kind).cmp(&key)) {
            Ok(i) => {
                let e = &mut self.edges[i];
                e.count += count;
                e.last_seen = e.last_seen.max(last_seen);
            }
            Err(i) => self.edges.insert(i, Edge { from, to, kind, count, last_seen }),
        }
    }

    /// Add another graph's counts to this one (merging two files). The current screen is the
    /// one with the later `updated`.
    pub fn merge(&mut self, other: &Graph) {
        if self.app.is_empty() {
            self.app.clone_from(&other.app);
        }
        for (id, n) in &other.nodes {
            match self.nodes.get_mut(id) {
                Some(m) => {
                    m.visits += n.visits;
                    m.first_seen = m.first_seen.min(n.first_seen);
                    m.last_seen = m.last_seen.max(n.last_seen);
                    m.args.extend(n.args.iter().cloned());
                }
                None => {
                    self.nodes.insert(id.clone(), n.clone());
                }
            }
        }
        for e in &other.edges {
            self.bump_edge(e.from.clone(), e.to.clone(), e.kind, e.count, e.last_seen);
        }
        if other.current.is_some() && (other.updated > self.updated || self.current.is_none()) {
            self.current.clone_from(&other.current);
            self.stack.clone_from(&other.stack);
            self.updated = other.updated;
        }
    }

    /// A new SDK session or app launch: forget the current screen and the back stack, keep the
    /// nodes, edges and counts. Without it the next launch's first event would record an edge
    /// from the last session's final screen.
    pub fn restart(&mut self) {
        self.current = None;
        self.stack.clear();
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a graph is plain data")
    }

    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut g: Graph = serde_json::from_str(text).map_err(ParseError::Json)?;
        if g.version != VERSION {
            return Err(ParseError::Version(g.version));
        }
        g.edges.sort_by(|a, b| (&a.from, &a.to, a.kind).cmp(&(&b.from, &b.to, b.kind)));
        g.restart();
        Ok(g)
    }

    /// The layered layout: same graph, same cells.
    pub fn layout(&self) -> Vec<Placed> {
        let mut preds: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut succs: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for e in self.edges.iter().filter(|e| e.kind == Kind::Forward && e.from != e.to) {
            preds.entry(&e.to).or_default().insert(&e.from);
            succs.entry(&e.from).or_default().insert(&e.to);
        }
        let mut layer: BTreeMap<&str, usize> = BTreeMap::new();
        let mut roots: Vec<&str> = self.nodes.keys().map(String::as_str).filter(|n| !preds.contains_key(n)).collect();
        loop {
            let mut queue = VecDeque::new();
            for &r in &roots {
                if layer.insert(r, 0).is_none() {
                    queue.push_back(r);
                }
            }
            while let Some(n) = queue.pop_front() {
                let d = layer[n];
                for &s in succs.get(n).into_iter().flatten() {
                    if !layer.contains_key(s) {
                        layer.insert(s, d + 1);
                        queue.push_back(s);
                    }
                }
            }
            // A cycle with no root leaves nodes unplaced: the smallest key starts the next pass.
            match self.nodes.keys().map(String::as_str).find(|n| !layer.contains_key(n)) {
                Some(n) => roots = vec![n],
                None => break,
            }
        }
        let rows = layer.values().copied().max().map_or(0, |m| m + 1);
        let mut by_row: Vec<Vec<&str>> = vec![Vec::new(); rows];
        for (n, r) in &layer {
            by_row[*r].push(n);
        }
        let mut col: BTreeMap<&str, f64> = BTreeMap::new();
        for row in &mut by_row {
            row.sort_by(|a, b| {
                let bary = |n: &&str| {
                    let cols: Vec<f64> = preds.get(n).into_iter().flatten().filter_map(|p| col.get(p).copied()).collect();
                    if cols.is_empty() { f64::MAX } else { cols.iter().sum::<f64>() / cols.len() as f64 }
                };
                bary(a).total_cmp(&bary(b)).then_with(|| a.cmp(b))
            });
            for (i, n) in row.iter().enumerate() {
                col.insert(n, i as f64);
            }
        }
        by_row
            .iter()
            .enumerate()
            .flat_map(|(r, row)| {
                row.iter().enumerate().map(move |(c, n)| Placed {
                    id: (*n).to_owned(),
                    x: c as i32 * (NODE_W + GAP_X),
                    y: r as i32 * (NODE_H + GAP_Y),
                    w: NODE_W,
                    h: NODE_H,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
