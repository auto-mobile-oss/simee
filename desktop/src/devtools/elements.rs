//! The Elements panel (#3850): simee's own window as the tree of elements Rune presented (key,
//! role, label, text, bounds), searchable; inspect mode, which outlines the element under the
//! pointer and selects it on a press; the selected element's box and computed styles, each color,
//! font and radius with the theme token that holds it; and copies of its key, tree path or
//! subtree as JSON. The rules are `sim_core::devtools_elements`; this reads
//! [`Tx::read_elements`] into its [`Tree`] and draws it.
//!
//! - **The source** is the presented frame's elements, read while the panel is showing (a closed
//!   host or another panel reads nothing). The host's own elements (its panel and the inspect
//!   layer) and the dock wrapper are left out, so the tree is the window as the app builds it.
//! - **Inspect** adds one transparent layer over the app (not the host): it follows the pointer
//!   and a press selects what is under it and turns inspect off. Closed, there is no layer.
//! - The published snapshot (the API's `elements` and `styles`) follows the tree and the
//!   selection and is dropped when the panel is not showing.

use std::collections::BTreeSet;
use std::sync::Mutex;

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, ElementInfo, PointerEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use serde_json::Value;
use sim_core::devtools_elements::{self as model, Font, MAX_NODES, Node, Paint, Palette, Tree};

use super::{Dock, chip, dock_side, lock, size};
use crate::State;

/// Rows of the tree drawn at most: the search narrows what is past them.
const ROWS: usize = 400;

/// The snapshot as the host last published it, for the publisher thread. Set while the panel shows.
pub static PUBLISHED: Mutex<Option<Value>> = Mutex::new(None);

/// What the panel remembers in the window.
#[derive(Default)]
pub struct Ui {
    pub tree: Tree,
    pub inspect: bool,
    /// The selected element's tree path.
    pub selected: Option<String>,
    /// The path of the element under the pointer while inspecting.
    pub hover: Option<String>,
    pub find: TextEdit,
    /// Paths folded shut.
    pub folded: BTreeSet<String>,
    /// What the last copy was, or what is wrong.
    pub reply: Option<String>,
    digest: Option<u64>,
}

// ----- reading the frame ------------------------------------------------------------------------

const ACCENTS: [&str; 6] = ["accent.blue", "accent.purple", "accent.pink", "accent.orange", "accent.green", "accent.graphite"];

fn rgba(c: Color) -> [f32; 4] {
    [c.r, c.g, c.b, c.a]
}

/// The theme's colors by name, in this appearance.
pub fn palette(dark: bool) -> Vec<(&'static str, [f32; 4])> {
    let t = tok::theme(dark);
    let mut out = vec![
        ("theme.bg", rgba(t.bg)),
        ("theme.card", rgba(t.card)),
        ("theme.card_border", rgba(t.card_border)),
        ("theme.text", rgba(t.text)),
        ("theme.text_secondary", rgba(t.text_secondary)),
        ("theme.separator", rgba(t.separator)),
        ("theme.control_track", rgba(t.control_track)),
        ("theme.control_off", rgba(t.control_off)),
        ("theme.indicator", rgba(t.indicator)),
        ("theme.knob", rgba(t.knob)),
        ("theme.hover", rgba(t.hover)),
        ("theme.press", rgba(t.press)),
        ("theme.shadow", rgba(t.shadow)),
        ("theme.shadow_soft", rgba(t.shadow_soft)),
        ("theme.edge", rgba(t.edge)),
        ("theme.knob_shadow", rgba(t.knob_shadow)),
    ];
    out.extend(ACCENTS.iter().enumerate().map(|(i, n)| (*n, rgba(tok::accent(i, dark)))));
    out
}

fn paint(c: Color, palette: Palette<'_>) -> Option<Paint> {
    (c.a > 0.0).then(|| Paint { hex: c.hex(), token: model::token_for(rgba(c), palette) })
}

/// The host's own elements: its panel and the inspect layer.
fn is_host(key: Option<&str>) -> bool {
    matches!(key, Some("devtools" | "devtools-inspect"))
}

/// The presented frame as a [`Tree`]: no exiting or virtual elements, none of the host's.
pub fn read(els: &[ElementInfo], dark: bool) -> Tree {
    let palette = palette(dark);
    // Where each listed element went in the tree: `None` for one left out, whose children go
    // to its nearest kept ancestor (the dock wrapper) or out with it (the host, an exit).
    let mut slot: Vec<Option<usize>> = Vec::with_capacity(els.len());
    let mut gone: Vec<bool> = Vec::with_capacity(els.len());
    let mut tree = Tree::default();
    for e in els {
        let parent_gone = e.parent.is_some_and(|p| gone.get(p).copied().unwrap_or(false));
        let out = parent_gone || e.exiting || is_host(e.key.as_deref());
        gone.push(out);
        let passthrough = !out && (e.virtual_extent || e.key.as_deref() == Some("devtools-dock"));
        if out || passthrough {
            slot.push(None);
            continue;
        }
        if tree.nodes.len() >= MAX_NODES {
            tree.truncated = true;
            slot.push(None);
            continue;
        }
        let mut up = e.parent;
        let parent = loop {
            match up {
                None => break None,
                Some(p) => match slot.get(p).copied().flatten() {
                    Some(n) => break Some(n),
                    None => up = els.get(p).and_then(|x| x.parent),
                },
            }
        };
        let index = tree.nodes.len();
        let depth = parent.map_or(0, |p| tree.nodes[p].depth + 1);
        slot.push(Some(index));
        tree.nodes.push(Node {
            index,
            parent,
            depth,
            path: e.path.clone(),
            key: e.key.clone(),
            role: e.role.to_owned(),
            label: model::clean(e.label.as_deref()),
            text: model::clean(e.text.as_deref()),
            rect: e.rect,
            visible: e.visible,
            inset: e.inset,
            margin: e.margin,
            clips: e.clips,
            scroll_axes: e.scroll_axes,
            scrolled: e.scrolled,
            opacity: e.opacity,
            layer_opacity: e.layer_opacity,
            scale: e.scale,
            radius: e.radius,
            fill: paint(e.fill, &palette),
            border: e.border_color.and_then(|c| paint(c, &palette)),
            text_color: e.text_color.and_then(|c| paint(c, &palette)),
            font: e.text_style.as_ref().map(|f| Font {
                family: f.family.clone(),
                size: f.size,
                weight: f.weight,
                line_height: f.line_height,
                tracking: f.tracking,
                italic: f.italic,
                token: model::type_token(f.size, f.weight),
            }),
            focusable: e.focusable,
        });
    }
    tree
}

/// Takes a read frame: whether the panel's picture changed. Publishes it for the API.
fn ingest(s: &mut State, els: &[ElementInfo]) -> bool {
    let tree = read(els, s.dark);
    let ui = &mut s.devtools.elements;
    let digest = tree.digest();
    ui.tree = tree;
    if ui.digest.replace(digest) == Some(digest) {
        return false;
    }
    publish(s);
    true
}

/// The snapshot as the window shows it.
pub fn snapshot(s: &State) -> Value {
    let ui = &s.devtools.elements;
    model::snapshot(&ui.tree, ui.selected.as_deref(), ui.inspect)
}

fn publish(s: &State) {
    *lock(&PUBLISHED) = Some(snapshot(s));
    super::publisher::dirty();
}

/// Every poll: while the panel shows, reads the presented frame; when it isn't, lets go of it.
pub fn poll(s: &mut State, tx: &mut Tx) {
    if super::selected(s).info.id != "elements" {
        let (read, published) = (s.devtools.elements.digest.take().is_some(), lock(&PUBLISHED).take().is_some());
        if read || published {
            let ui = &mut s.devtools.elements;
            (ui.tree, ui.inspect, ui.hover) = (Tree::default(), false, None);
            super::publisher::dirty();
        }
        return;
    }
    tx.read_elements(|s: &mut State, els: &[ElementInfo], tx: &mut Tx| {
        if ingest(s, els) {
            tx.request_poll();
        }
    });
}

/// The host closed: nothing is kept.
pub fn release(s: &mut State) {
    s.devtools.elements = Ui::default();
    *lock(&PUBLISHED) = None;
}

// ----- inspect ----------------------------------------------------------------------------------

fn node<'a>(ui: &'a Ui, path: &Option<String>) -> Option<&'a Node> {
    path.as_deref().and_then(|p| ui.tree.find_path(p)).map(|i| &ui.tree.nodes[i])
}

fn toggle_inspect(s: &mut State) {
    let ui = &mut s.devtools.elements;
    ui.inspect = !ui.inspect;
    ui.hover = None;
    ui.reply = None;
    publish(s);
}

fn hover_at(s: &mut State, x: f32, y: f32) {
    let ui = &mut s.devtools.elements;
    let hit = ui.tree.hit(x, y).map(|i| ui.tree.nodes[i].path.clone());
    if ui.hover != hit {
        ui.hover = hit;
    }
}

fn pick(s: &mut State) {
    let ui = &mut s.devtools.elements;
    if let Some(path) = ui.hover.take() {
        ui.selected = Some(path);
    }
    ui.inspect = false;
    ui.reply = None;
    publish(s);
}

fn select(s: &mut State, path: &str) {
    s.devtools.elements.selected = Some(path.to_owned());
    s.devtools.elements.reply = None;
    publish(s);
}

/// The inspect layer and the outlines, as children of the app's root: none when the panel isn't
/// showing and nothing is selected. The root sits at the window's left edge unless the host is
/// docked there.
pub fn overlay(s: &State) -> Option<El> {
    if super::selected(s).info.id != "elements" {
        return None;
    }
    let ui = &s.devtools.elements;
    let shift = if dock_side(s) == Dock::Left { size(s) } else { 0.0 };
    let outline = |n: &Node, key: &str, hue: Color, label: bool| {
        let [x, y, w, h] = n.visible;
        let mut o = el()
            .key(key.to_owned())
            .absolute(x - shift, y)
            .size(w.max(1.0), h.max(1.0))
            .border(2.0, hue)
            .fill(hue.alpha(0.12))
            .instant_changes()
            .inert();
        if label {
            let name = n.key.clone().unwrap_or_else(|| n.role.clone());
            o = o.child(
                text(format!("{name}  {:.0}×{:.0}", n.rect[2], n.rect[3]))
                    .font(type_::MONO_CAPTION)
                    .color(Color::WHITE)
                    .px(4.0)
                    .fill(hue)
                    .inert(),
            );
        }
        o
    };
    let mut layer = el().key("devtools-inspect").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    if ui.inspect {
        layer = layer
            .on_pointer_move_local(move |s: &mut State, p: PointerEvent, _: &mut Tx| hover_at(s, p.window_x, p.window_y))
            .on_press(pick);
    } else {
        layer = layer.inert();
    }
    if let Some(n) = node(ui, &ui.selected) {
        layer = layer.child(outline(n, "devtools-inspect-selected", tok::accent(0, s.dark), false));
    }
    if ui.inspect
        && let Some(n) = node(ui, &ui.hover)
    {
        layer = layer.child(outline(n, "devtools-inspect-hover", tok::accent(3, s.dark), true));
    }
    Some(layer)
}

// ----- the view ---------------------------------------------------------------------------------

fn fold(s: &mut State, path: &str) {
    let folded = &mut s.devtools.elements.folded;
    if !folded.remove(path) {
        folded.insert(path.to_owned());
    }
}

fn say(ui: &mut Ui, what: &str, tx: &mut Tx, copy: String) {
    ui.reply = Some(format!("copied {what}"));
    tx.copy(copy);
}

fn copy_key(s: &mut State, tx: &mut Tx) {
    let ui = &mut s.devtools.elements;
    match node(ui, &ui.selected).and_then(|n| n.key.clone()) {
        Some(k) => say(ui, "the key", tx, k),
        None => ui.reply = Some("the selected element has no key".into()),
    }
}

fn copy_path(s: &mut State, tx: &mut Tx) {
    let ui = &mut s.devtools.elements;
    match ui.selected.as_deref().and_then(|p| ui.tree.find_path(p)) {
        Some(i) => {
            let trail = ui.tree.trail(i);
            say(ui, "the tree path", tx, trail);
        }
        None => ui.reply = Some("nothing is selected".into()),
    }
}

fn copy_subtree(s: &mut State, tx: &mut Tx) {
    let ui = &mut s.devtools.elements;
    match ui.selected.as_deref().and_then(|p| ui.tree.find_path(p)) {
        Some(i) => {
            let json = serde_json::to_string_pretty(&ui.tree.subtree(i)).unwrap_or_default();
            say(ui, "the subtree as JSON", tx, json);
        }
        None => ui.reply = Some("nothing is selected".into()),
    }
}

#[cfg(test)]
pub fn select_for_test(s: &mut State, path: &str) {
    select(s, path);
}

fn find_edited(s: &mut State, _: &mut Tx) {
    s.devtools.elements.reply = None;
}

fn num(v: f32) -> String {
    if (v - v.round()).abs() < 0.05 { format!("{v:.0}") } else { format!("{v:.1}") }
}

fn rect_text(r: [f32; 4]) -> String {
    format!("{}, {}  {}×{}", num(r[0]), num(r[1]), num(r[2]), num(r[3]))
}

fn edges_text(e: [f32; 4]) -> String {
    format!("{} {} {} {}", num(e[0]), num(e[1]), num(e[2]), num(e[3]))
}

fn paint_text(p: &Paint) -> String {
    match &p.token {
        Some(t) => format!("{}  {t}", p.hex),
        None => format!("{}  (no token)", p.hex),
    }
}

/// The details lines of the selected element: name and value.
fn details(n: &Node) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("rect", rect_text(n.rect)),
        ("padding + border", edges_text(n.inset)),
        ("margin", edges_text(n.margin)),
        ("visible", format!("{}{}", rect_text(n.visible), if n.clips { "  (clips children)" } else { "" })),
        (
            "scroll offset",
            format!("{} {}{}", num(n.scrolled[0]), num(n.scrolled[1]), if n.scroll_axes.iter().any(|a| *a) { "  (scrolls)" } else { "" }),
        ),
        ("layer", format!("opacity {:.2}, layer opacity {:.2}, scale {:.2}", n.opacity, n.layer_opacity, n.scale)),
        ("radius", format!("{}  {}", num(n.radius), model::radius_token(n.radius).unwrap_or("(no token)"))),
    ];
    for (name, p) in [("fill", &n.fill), ("border", &n.border), ("text color", &n.text_color)] {
        if let Some(p) = p {
            out.push((name, paint_text(p)));
        }
    }
    if let Some(f) = &n.font {
        out.push((
            "font",
            format!(
                "{} {}/{} {}  {}",
                f.family.as_deref().unwrap_or("default"),
                num(f.size),
                num(f.line_height),
                num(f.weight),
                f.token.as_deref().unwrap_or("(no token)")
            ),
        ));
    }
    out
}

fn tree_rows(s: &State, t: Theme) -> El {
    let ui = &s.devtools.elements;
    let shown: Vec<usize> = if ui.find.text.trim().is_empty() {
        // Whole tree, minus what a folded ancestor hides.
        let mut hidden = vec![false; ui.tree.nodes.len()];
        let mut out = Vec::new();
        for n in &ui.tree.nodes {
            let under = n.parent.is_some_and(|p| hidden[p] || ui.folded.contains(&ui.tree.nodes[p].path));
            hidden[n.index] = under;
            if !under {
                out.push(n.index);
            }
        }
        out
    } else {
        ui.tree.search(&ui.find.text)
    };
    let has_children: BTreeSet<usize> = ui.tree.nodes.iter().filter_map(|n| n.parent).collect();
    let mut list = col().key("devtools-elements-tree").w_full().min_w(0.0).gap(1.0).px(8.0);
    for &i in shown.iter().take(ROWS) {
        let n = &ui.tree.nodes[i];
        let name = n.key.clone().unwrap_or_else(|| format!("<{}>", n.role));
        let extra = n.label.clone().or_else(|| n.text.clone()).unwrap_or_default();
        let path = n.path.clone();
        let chosen = ui.selected.as_deref() == Some(n.path.as_str());
        let hovered = ui.hover.as_deref() == Some(n.path.as_str());
        let arrow = if has_children.contains(&i) && ui.find.text.trim().is_empty() {
            if ui.folded.contains(&n.path) { "▸" } else { "▾" }
        } else {
            " "
        };
        let fold_path = n.path.clone();
        let mut line = row()
            .key(format!("devtools-element-{i}"))
            .role("row")
            .label(format!("{name} {extra}"))
            .w_full()
            .gap(6.0)
            .center_y()
            .hover(t.hover)
            .radius(radius::SM)
            .on_press(move |s: &mut State| select(s, &path))
            .child(row().w(n.depth.min(24) as f32 * 12.0).h(1.0))
            .child(
                text(arrow)
                    .key(format!("devtools-element-fold-{i}"))
                    .font(type_::MONO_CAPTION)
                    .color(t.text_secondary)
                    .on_press(move |s: &mut State| fold(s, &fold_path)),
            )
            .child(text(name).font(type_::MONO_CAPTION).color(t.text))
            .child(text(n.role.clone()).font(type_::MONO_CAPTION).color(t.text_secondary))
            .child(text(extra).font(type_::MONO_CAPTION).color(t.text_secondary).truncate().grow(1.0).min_w(0.0));
        if chosen || hovered {
            line = line.fill(if chosen { t.control_off } else { t.hover });
        }
        list = list.child(line);
    }
    if shown.is_empty() {
        list = list.child(text("Nothing matches").key("devtools-elements-empty").font(type_::BODY).color(t.text_secondary));
    }
    list.scroll(ScrollSpec { stick_bottom: false }).grow(1.0).min_w(0.0).min_h(0.0)
}

fn details_pane(s: &State, t: Theme) -> El {
    let ui = &s.devtools.elements;
    let mut pane = col().key("devtools-elements-details").w(320.0).h_full().gap(2.0).px(8.0);
    match node(ui, &ui.selected) {
        Some(n) => {
            pane = pane.child(text(ui.tree.trail(n.index)).key("devtools-elements-trail").font(type_::SECTION).color(t.text).wrap());
            for (name, value) in details(n) {
                pane = pane.child(
                    row()
                        .key(format!("devtools-elements-prop-{}", name.replace(' ', "-")))
                        .role("row")
                        .label(format!("{name}: {value}"))
                        .w_full()
                        .gap(6.0)
                        .child(text(name).font(type_::MONO_CAPTION).color(t.text_secondary).w(110.0))
                        .child(text(value).font(type_::MONO_CAPTION).color(t.text).wrap().grow(1.0).min_w(0.0)),
                );
            }
        }
        None => {
            pane = pane.child(
                text("Nothing selected: Inspect, then press an element")
                    .key("devtools-elements-none")
                    .font(type_::BODY)
                    .color(t.text_secondary),
            );
        }
    }
    pane.scroll(ScrollSpec { stick_bottom: false })
}

pub fn view(s: &State, t: Theme) -> El {
    let ui = &s.devtools.elements;
    let lint = ui.tree.lint();
    let status = format!(
        "{} elements{}  ·  {} unkeyed controls  ·  {} duplicate keys{}",
        ui.tree.nodes.len(),
        if ui.tree.truncated { " (cut)" } else { "" },
        lint.unkeyed_controls.len(),
        lint.duplicate_keys.len(),
        ui.reply.as_ref().map(|r| format!("  ·  {r}")).unwrap_or_default(),
    );
    let bar = row()
        .key("devtools-elements-bar")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .child(chip(
            "devtools-elements-inspect",
            "Inspect",
            "Pick an element by pressing it in the window",
            Some(ui.inspect),
            t,
            toggle_inspect,
        ))
        .child(
            rune::text_input(&ui.find, type_::BODY)
                .key("devtools-elements-find")
                .label("Find elements")
                .single_line()
                .placeholder("find key, role, label or text", t.text_secondary)
                .color(t.text)
                .px(8.0)
                .py(3.0)
                .radius(radius::SM)
                .fill(t.control_off)
                .grow(1.0)
                .min_w(80.0)
                .on_edit(|s: &mut State| &mut s.devtools.elements.find)
                .on_input_change(find_edited),
        )
        .child(chip("devtools-elements-copy-key", "Key", "Copy the selected element's key", None, t, |_| {}).on_press(copy_key))
        .child(chip("devtools-elements-copy-path", "Path", "Copy the selected element's tree path", None, t, |_| {}).on_press(copy_path))
        .child(
            chip("devtools-elements-copy-tree", "Subtree", "Copy the selected element and everything under it as JSON", None, t, |_| {})
                .on_press(copy_subtree),
        );
    col()
        .key("devtools-elements")
        .w_full()
        .gap(4.0)
        .child(bar)
        .child(text(status).key("devtools-elements-status").font(type_::LABEL).color(t.text_secondary).px(8.0))
        .child(row().w_full().grow(1.0).min_h(0.0).child(tree_rows(s, t)).child(details_pane(s, t)))
}
