//! The model behind the DevTools Elements panel (#3850, part of #3842): simee's own window as a
//! tree of elements (key, role, label, text, bounds), what is under a point, the selected
//! element's box and computed styles with the theme token that holds each, a search, and the
//! checks that catch unkeyed controls and duplicate keys. Pure: no window, no clock and no I/O,
//! so the rules are tested headlessly; `desktop/src/devtools/elements.rs` reads Rune's presented
//! frame into a [`Tree`] and draws it, and `devtools_store` carries the snapshot to the API.
//!
//! - **The tree** is the presented frame's elements in paint order (a parent before its children,
//!   a later sibling over an earlier one). The host's own elements are left out by the caller;
//!   a snapshot carries at most [`MAX_NODES`] and says when it cut.
//! - **Redaction**: an element's label and text pass through [`redact_text`] and are cut to
//!   [`MAX_TEXT`] characters as a node is built, so no view, copy or snapshot carries a secret.
//! - **Tokens**: a color is matched to the theme's colors ([`token_for`]), a font size and
//!   weight to the type scale ([`type_token`]) and a radius to the radius scale
//!   ([`radius_token`]); no match is `None`, which says the value is not from a token.

use std::collections::BTreeMap;
use std::hash::{Hash as _, Hasher as _};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::devtools::{SNAPSHOT_VERSION, redact_text};

/// Elements a snapshot and a copied tree carry at most.
pub const MAX_NODES: usize = 1_500;

/// The longest label or text kept, in characters.
pub const MAX_TEXT: usize = 120;

/// Elements the API's `elements` view returns by default.
pub const DEFAULT_LIMIT: usize = 300;

/// Roles of elements a person presses or types into: one with no key is reported by [`Tree::lint`].
pub const CONTROL_ROLES: &[&str] =
    &["button", "checkbox", "switch", "radio", "tab", "slider", "textbox", "text_input", "link", "menuitem", "combobox", "toggle"];

/// The radius scale (`rune::tok::radius`), by token name.
pub const RADII: &[(&str, f32)] = &[("radius::SM", 6.0), ("radius::MD", 8.0), ("radius::LG", 12.0)];

/// The type scale (`rune::tok::type_`): token, size, weight.
pub const TYPES: &[(&str, f32, f32)] = &[
    ("type_::BODY", 13.0, 400.0),
    ("type_::LABEL", 12.0, 500.0),
    ("type_::SECTION", 11.5, 600.0),
    ("type_::TITLE", 13.0, 600.0),
    ("type_::MONO_CAPTION", 12.0, 500.0),
];

/// A color as RGBA channels (the runtime's own), with a name for each theme color.
pub type Palette<'a> = &'a [(&'a str, [f32; 4])];

/// A color: its `#rrggbbaa` text and the theme colors that hold it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paint {
    pub hex: String,
    /// The theme token (`theme.card`), or several joined with ` / ` where the theme gives two
    /// names the same value in this appearance; `None` for a color the theme doesn't hold.
    pub token: Option<String>,
}

/// A resolved font.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Font {
    pub family: Option<String>,
    pub size: f32,
    pub weight: f32,
    pub line_height: f32,
    pub tracking: f32,
    pub italic: bool,
    /// The type scale entry (`type_::BODY`), or entries joined with ` / ` where two share a size and weight.
    pub token: Option<String>,
}

/// One element of the presented frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub index: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    /// The tree path Rune gives it: unique within a frame.
    pub path: String,
    pub key: Option<String>,
    pub role: String,
    pub label: Option<String>,
    pub text: Option<String>,
    /// `[x, y, width, height]` in window points.
    pub rect: [f32; 4],
    /// The part of `rect` its ancestors' clips leave visible.
    pub visible: [f32; 4],
    /// Padding plus border `[left, top, right, bottom]`.
    pub inset: [f32; 4],
    pub margin: [f32; 4],
    /// It clips its descendants.
    pub clips: bool,
    pub scroll_axes: [bool; 2],
    /// How far scrolling carries it from where it would sit unscrolled, `[x, y]`.
    pub scrolled: [f32; 2],
    pub opacity: f32,
    /// The static layer opacity, ancestors included.
    pub layer_opacity: f32,
    pub scale: f32,
    pub radius: f32,
    pub fill: Option<Paint>,
    pub border: Option<Paint>,
    pub text_color: Option<Paint>,
    pub font: Option<Font>,
    pub focusable: bool,
}

/// `s` redacted and cut to [`MAX_TEXT`] characters; `None` stays `None` and empty is `None`.
pub fn clean(s: Option<&str>) -> Option<String> {
    let s = s.filter(|s| !s.is_empty())?;
    let r = redact_text(s);
    Some(if r.chars().count() > MAX_TEXT { format!("{}…", r.chars().take(MAX_TEXT).collect::<String>()) } else { r })
}

/// The theme colors that hold `rgba` (each channel within a quarter of an 8-bit step), joined
/// with ` / `; `None` when none does.
pub fn token_for(rgba: [f32; 4], palette: Palette<'_>) -> Option<String> {
    let names: Vec<&str> =
        palette.iter().filter(|(_, c)| c.iter().zip(rgba).all(|(a, b)| (a - b).abs() <= 1.0 / 1020.0)).map(|(n, _)| *n).collect();
    (!names.is_empty()).then(|| names.join(" / "))
}

/// The type scale entries with this size and weight.
pub fn type_token(size: f32, weight: f32) -> Option<String> {
    let names: Vec<&str> =
        TYPES.iter().filter(|(_, s, w)| (s - size).abs() < 0.01 && (w - weight).abs() < 0.5).map(|(n, _, _)| *n).collect();
    (!names.is_empty()).then(|| names.join(" / "))
}

/// The radius scale entry for this radius.
pub fn radius_token(radius: f32) -> Option<&'static str> {
    RADII.iter().find(|(_, r)| (r - radius).abs() < 0.01).map(|(n, _)| *n)
}

fn contains(r: [f32; 4], x: f32, y: f32) -> bool {
    r[2] > 0.0 && r[3] > 0.0 && x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

/// Controls with no key and keys used twice: what the panel flags.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lint {
    /// Paths of controls ([`CONTROL_ROLES`]) with no key.
    pub unkeyed_controls: Vec<String>,
    /// Each key that more than one element has, with the paths that have it.
    pub duplicate_keys: BTreeMap<String, Vec<String>>,
}

/// The presented frame's elements, in paint order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// The frame had more than [`MAX_NODES`] elements and the rest were left out.
    pub truncated: bool,
}

impl Tree {
    /// The index of the element with this path.
    pub fn find_path(&self, path: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.path == path)
    }

    /// The element under a point: the last in paint order whose visible part holds it, so the
    /// deepest and topmost.
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.nodes.iter().rposition(|n| contains(n.visible, x, y))
    }

    /// Indices of the elements whose key, role, label, text or path contains `needle` (any case).
    /// An empty needle matches all.
    pub fn search(&self, needle: &str) -> Vec<usize> {
        let needle = needle.trim().to_lowercase();
        self.nodes
            .iter()
            .filter(|n| {
                needle.is_empty()
                    || [Some(n.path.as_str()), n.key.as_deref(), Some(n.role.as_str()), n.label.as_deref(), n.text.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|f| f.to_lowercase().contains(&needle))
            })
            .map(|n| n.index)
            .collect()
    }

    /// Unkeyed controls and duplicate keys.
    pub fn lint(&self) -> Lint {
        let mut by_key: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut out = Lint::default();
        for n in &self.nodes {
            match n.key.as_deref() {
                Some(k) => by_key.entry(k).or_default().push(&n.path),
                None if CONTROL_ROLES.contains(&n.role.as_str()) => out.unkeyed_controls.push(n.path.clone()),
                None => {}
            }
        }
        out.duplicate_keys = by_key
            .into_iter()
            .filter(|(_, p)| p.len() > 1)
            .map(|(k, p)| (k.to_owned(), p.into_iter().map(str::to_owned).collect()))
            .collect();
        out
    }

    /// The element's chain from the root: its keys where it has one, its role where it hasn't.
    pub fn trail(&self, index: usize) -> String {
        let mut parts = Vec::new();
        let mut at = self.nodes.get(index);
        while let Some(n) = at {
            parts.push(n.key.clone().unwrap_or_else(|| n.role.clone()));
            at = n.parent.and_then(|p| self.nodes.get(p));
        }
        parts.reverse();
        parts.join("/")
    }

    /// The element and everything under it, nested: the JSON the panel copies.
    pub fn subtree(&self, index: usize) -> Value {
        let Some(n) = self.nodes.get(index) else { return Value::Null };
        let mut kids: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for c in &self.nodes[index + 1..] {
            if let Some(p) = c.parent {
                kids.entry(p).or_default().push(c.index);
            }
        }
        self.nest(n, &kids)
    }

    fn nest(&self, n: &Node, kids: &BTreeMap<usize, Vec<usize>>) -> Value {
        let mut v = brief(n);
        let children: Vec<Value> =
            kids.get(&n.index).into_iter().flatten().filter_map(|c| self.nodes.get(*c)).map(|c| self.nest(c, kids)).collect();
        if !children.is_empty() {
            v["children"] = Value::Array(children);
        }
        v
    }

    /// A hash of what the panel shows (identity, text and bounds rounded to a point), to tell
    /// when the frame changed.
    pub fn digest(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for n in &self.nodes {
            (&n.path, &n.key, &n.role, &n.label, &n.text).hash(&mut h);
            for v in n.rect.iter().chain(&n.visible).chain(&n.scrolled) {
                (v.round() as i64).hash(&mut h);
            }
            ((n.opacity * 100.0) as i64, (n.layer_opacity * 100.0) as i64, (n.radius * 10.0) as i64).hash(&mut h);
            for p in [&n.fill, &n.border, &n.text_color].into_iter().flatten() {
                (&p.hex, &p.token).hash(&mut h);
            }
            if let Some(f) = &n.font {
                ((f.size * 10.0) as i64, (f.weight * 10.0) as i64, &f.family, f.italic).hash(&mut h);
            }
        }
        self.truncated.hash(&mut h);
        h.finish()
    }
}

/// The identity of an element and its bounds: one row of a snapshot, one node of a copied tree.
pub fn brief(n: &Node) -> Value {
    let mut v = json!({"index": n.index, "depth": n.depth, "path": n.path, "role": n.role, "rect": n.rect});
    for (k, f) in [("key", &n.key), ("label", &n.label), ("text", &n.text)] {
        if let Some(f) = f {
            v[k] = f.clone().into();
        }
    }
    if let Some(p) = n.parent {
        v["parent"] = p.into();
    }
    v
}

/// The selected element's box: its rect, padding with border, margin, clip, scroll offset and
/// layer.
pub fn box_model(n: &Node) -> Value {
    json!({
        "rect": n.rect,
        "padding_and_border": n.inset,
        "margin": n.margin,
        "clip": {"clips_children": n.clips, "visible": n.visible},
        "scroll": {"axes": n.scroll_axes, "offset": n.scrolled},
        "layer": {"opacity": n.opacity, "layer_opacity": n.layer_opacity, "scale": n.scale},
    })
}

/// The selected element's computed styles, each color, font and radius with its theme token.
pub fn styles(n: &Node) -> Value {
    let mut v = json!({"radius": {"value": n.radius, "token": radius_token(n.radius)}, "scale": n.scale, "opacity": n.opacity});
    for (k, p) in [("fill", &n.fill), ("border_color", &n.border), ("text_color", &n.text_color)] {
        if let Some(p) = p {
            v[k] = json!({"value": p.hex, "token": p.token});
        }
    }
    if let Some(f) = &n.font {
        v["font"] = serde_json::to_value(f).unwrap_or(Value::Null);
    }
    v
}

/// The elements panel's snapshot: the frame's nodes, what is selected (its box and styles in
/// full) and what the checks found.
pub fn snapshot(tree: &Tree, selected: Option<&str>, inspecting: bool) -> Value {
    let chosen = selected.and_then(|p| tree.find_path(p)).map(|i| &tree.nodes[i]);
    let selected = chosen.map(|n| {
        let mut v = brief(n);
        v["trail"] = tree.trail(n.index).into();
        v["box"] = box_model(n);
        v["styles"] = styles(n);
        v
    });
    json!({
        "panel": "elements",
        "version": SNAPSHOT_VERSION,
        "inspecting": inspecting,
        "count": tree.nodes.len(),
        "truncated": tree.truncated,
        "selected": selected,
        "lint": tree.lint(),
        "nodes": tree.nodes.iter().map(brief).collect::<Vec<_>>(),
    })
}

fn matches(v: &Value, needle: &str) -> bool {
    needle.is_empty()
        || ["path", "key", "role", "label", "text"].iter().any(|k| v[*k].as_str().is_some_and(|s| s.to_lowercase().contains(needle)))
}

/// The published snapshot cut to what a call asks: only the nodes that contain `find` (any case)
/// and the first `limit` of them (default [`DEFAULT_LIMIT`], at most [`MAX_NODES`]).
pub fn elements_view(snapshot: &Value, find: Option<&str>, limit: Option<usize>) -> Result<Value, String> {
    let nodes = snapshot["nodes"].as_array().ok_or("elements snapshot: no nodes")?;
    let needle = find.unwrap_or("").trim().to_lowercase();
    let shown: Vec<&Value> = nodes.iter().filter(|n| matches(n, &needle)).collect();
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_NODES);
    let mut out = snapshot.clone();
    out["shown"] = shown.len().into();
    out["nodes"] = Value::Array(shown.into_iter().take(limit).cloned().collect());
    Ok(out)
}

/// The selected element's box and styles from the published snapshot.
pub fn styles_view(snapshot: &Value) -> Result<Value, String> {
    let sel = &snapshot["selected"];
    if sel.is_null() {
        return Err("no element is selected: turn on Inspect in the Elements panel and press an element".to_owned());
    }
    Ok(json!({
        "panel": "styles",
        "version": SNAPSHOT_VERSION,
        "element": {"path": sel["path"], "key": sel["key"], "role": sel["role"], "trail": sel["trail"]},
        "box": sel["box"],
        "styles": sel["styles"],
    }))
}

#[cfg(test)]
mod tests;
