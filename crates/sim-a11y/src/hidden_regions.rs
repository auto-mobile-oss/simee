//! The parts of a Compose screen whose content accessibility likely can't see (#4474): AutoMobile's
//! `contentHiddenRegions`, the frame's `hidden_regions`, so a lookup or a tap that finds nothing
//! there can be explained. The usual cause is an `AndroidView` in Compose that hides its descendants
//! (`no-hide-descendants`), or one that draws its own content.
//!
//! The rule is `ViewHierarchyExtractor.kt`'s `detectContentHiddenRegions`, over the nodes as the
//! reader read them, before any pruning. Below a node whose class contains `ComposeView` (the host),
//! a node is a region when it has no text or description, can't be clicked, long-clicked or
//! scrolled, its direct children that show something cover at most [`MAX_CHILD_COVERAGE`] of it, and
//! what is left of it inside its host, its window and its display covers more than
//! [`MIN_SCREEN_SHARE`] of the display. The outermost such node is the region, and nothing below it
//! is looked at. It is a guess from the shape of the tree: a sparse screen (one line of text in an
//! empty page) fits it too, in AutoMobile as here.
//!
//! Where it differs from AutoMobile:
//! - AutoMobile's extraction drops an empty leaf that says nothing (only the baseline actions) from
//!   API 30, so such a leaf is never a region there. Here it is one: a view that hides everything
//!   can look like that. As in AutoMobile from API 30, it counts for nothing in its parent's coverage.
//! - A region is clipped to the window it is in. AutoMobile's server clips to the window the region
//!   overlaps most, because its regions don't say theirs.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::automobile::{self as am, Rules};
use super::{A11yNode, Bounds, Role};

/// `CONTENT_HIDDEN_REASON_COMPOSE_INTEROP`.
pub const COMPOSE_INTEROP: &str = "compose-interop-no-hide-descendants";
/// `MIN_HIDDEN_REGION_SCREEN_AREA`: a region covers more than this share of its display.
pub const MIN_SCREEN_SHARE: f64 = 0.25;
/// `MAX_VISIBLE_CHILD_COVERAGE`: more of a node covered by its children, and it isn't hidden.
pub const MAX_CHILD_COVERAGE: f64 = 0.25;

/// A part of the screen whose content the tree likely lacks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenRegion {
    /// The window it is in.
    pub window: i64,
    /// In the display's pixels, inside its Compose host, its window and the display.
    pub bounds: Bounds,
    /// [`COMPOSE_INTEROP`].
    pub reason: String,
    /// The share of its display it covers, in whole percent, rounded down.
    pub area_percent: i64,
}

/// A node as a frame's JSON or a receiver's held frame has it.
pub(crate) trait Elem<'a>: Copy {
    /// The node's members; `children` may be among them.
    fn fields(self) -> &'a Map<String, Value>;
    fn kids(self) -> impl Iterator<Item = Self>;
}

#[derive(Clone, Copy)]
struct Json<'a>(&'a Map<String, Value>);

impl<'a> Elem<'a> for Json<'a> {
    fn fields(self) -> &'a Map<String, Value> {
        self.0
    }

    fn kids(self) -> impl Iterator<Item = Self> {
        self.0.get("children").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object).map(Json)
    }
}

/// The regions of an Android observe frame's JSON, whose windows are as the reader read them.
pub fn of_frame(observe: &Value) -> Vec<HiddenRegion> {
    let windows = observe.get("windows").and_then(Value::as_array).into_iter().flatten().filter_map(|w| {
        let fields = w.as_object()?;
        Some((fields.get("id")?.as_i64()?, fields, Json(fields.get("root")?.as_object()?)))
    });
    find(observe.get("displays"), windows)
}

/// Writes `regions` to a frame's envelope, which has no such member when there is none.
pub(crate) fn put(envelope: &mut Map<String, Value>, regions: &[HiddenRegion]) {
    if regions.is_empty() {
        envelope.remove("hidden_regions");
    } else {
        envelope.insert("hidden_regions".into(), json!(regions));
    }
}

/// The regions of `windows` (each its id, its own fields and its root), in their order. Two with the
/// same box on one display are one, the first.
pub(crate) fn find<'a, E: Elem<'a>>(
    displays: Option<&Value>,
    windows: impl Iterator<Item = (i64, &'a Map<String, Value>, E)>,
) -> Vec<HiddenRegion> {
    let mut found: Vec<(i64, HiddenRegion)> = Vec::new();
    for (window, fields, root) in windows {
        let display = fields.get("display").and_then(Value::as_i64).unwrap_or(0);
        let Some(screen) = size_of(displays, display) else { continue };
        let area = bounds_of(fields).filter(|b| !am::zero_area(Some(*b)));
        let mut search = Search { window, screen, area, found: Vec::new() };
        search.visit(root, None);
        for region in search.found {
            if !found.iter().any(|(d, r)| *d == display && r.bounds == region.bounds) {
                found.push((display, region));
            }
        }
    }
    found.into_iter().map(|(_, r)| r).collect()
}

/// The box of display `id`, when it has a size.
fn size_of(displays: Option<&Value>, id: i64) -> Option<Bounds> {
    let d = displays?.as_array()?.iter().find(|d| d.get("id").and_then(Value::as_i64) == Some(id))?;
    let side = |name: &str| i32::try_from(d.get(name)?.as_i64()?).ok().filter(|n| *n > 0);
    Some(Bounds { x: 0, y: 0, width: side("width")?, height: side("height")? })
}

fn bounds_of(fields: &Map<String, Value>) -> Option<Bounds> {
    fields.get("bounds").and_then(|b| Bounds::deserialize(b).ok())
}

fn native<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    fields.get("native")?.get(name)
}

/// One window's search.
struct Search {
    window: i64,
    screen: Bounds,
    /// The window's box; `None` when it has none to clip to.
    area: Option<Bounds>,
    found: Vec<HiddenRegion>,
}

impl Search {
    /// `visit`: `host` is the box of the nearest Compose host above `node`.
    fn visit<'a, E: Elem<'a>>(&mut self, node: E, host: Option<Bounds>) {
        let fields = node.fields();
        let bounds = bounds_of(fields);
        if self.offscreen(bounds) {
            return;
        }
        if let (Some(b), Some(h)) = (bounds, host)
            && let Some(region) = self.region(node, b, h)
        {
            self.found.push(region);
            return;
        }
        let is_host = native(fields, "class").and_then(Value::as_str).is_some_and(|c| c.contains("ComposeView"));
        let below = if is_host { bounds.or(host) } else { host };
        for kid in node.kids().take(am::MAX_CHILDREN) {
            self.visit(kid, below);
        }
    }

    /// `composeInteropHiddenRegion`: the region `node` is, or `None`.
    fn region<'a, E: Elem<'a>>(&self, node: E, bounds: Bounds, host: Bounds) -> Option<HiddenRegion> {
        let on_screen = bounds.intersection(&host).intersection(&self.screen);
        let shown = self.area.map_or(on_screen, |w| on_screen.intersection(&w));
        let share = shown.area() as f64 / self.screen.area() as f64;
        if share <= MIN_SCREEN_SHARE || says_or_does(node.fields()) || self.child_coverage(node, bounds) > MAX_CHILD_COVERAGE {
            return None;
        }
        let area_percent = shown.area() * 100 / self.screen.area();
        Some(HiddenRegion { window: self.window, bounds: shown, reason: COMPOSE_INTEROP.to_owned(), area_percent })
    }

    /// `directChildCoverage`: the share of `bounds` under the children that show something, a pixel
    /// under two of them counted twice.
    fn child_coverage<'a, E: Elem<'a>>(&self, node: E, bounds: Bounds) -> f64 {
        let kids = node.kids().take(am::MAX_CHILDREN).filter(|k| self.shows(*k));
        let covered: i64 = kids.filter_map(|k| bounds_of(k.fields())).map(|b| b.intersection(&bounds).area()).sum();
        covered as f64 / bounds.area() as f64
    }

    fn offscreen(&self, bounds: Option<Bounds>) -> bool {
        am::offscreen(bounds, Some((self.screen.width, self.screen.height)))
    }

    /// Whether AutoMobile's extraction keeps `node` (`extractNodeInfo`, [`am::extract_within`]).
    fn kept<'a, E: Elem<'a>>(&self, node: E) -> bool {
        let bounds = bounds_of(node.fields());
        if self.offscreen(bounds) {
            return false;
        }
        let empty = am::zero_area(bounds);
        if node.kids().next().is_none() {
            return !empty && meets_criteria(node.fields());
        }
        !empty || self.keeps_a_child(node)
    }

    fn keeps_a_child<'a, E: Elem<'a>>(&self, node: E) -> bool {
        node.kids().take(am::MAX_CHILDREN).any(|k| self.kept(k))
    }

    /// `visibleChildren`: whether a kept node holds another one, or says something itself.
    fn shows<'a, E: Elem<'a>>(&self, node: E) -> bool {
        self.kept(node) && (self.keeps_a_child(node) || meets_criteria(node.fields()))
    }
}

/// `hasTextContent` or `isInteractive`.
fn says_or_does(fields: &Map<String, Value>) -> bool {
    let text = |name: &str| native(fields, name).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    let lists = |v: Option<&Value>, names: &[&str]| {
        v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).any(|s| names.contains(&s))
    };
    text("text")
        || text("desc")
        || lists(native(fields, "flags"), &["clickable", "scrollable", "long_clickable"])
        || lists(fields.get("actions"), &["click", "long_click", "scroll_forward", "scroll_backward"])
}

/// [`am::meets_criteria`] by the API 30 rules, of what it reads of a node.
fn meets_criteria(fields: &Map<String, Value>) -> bool {
    let mut n = A11yNode::new(Role::Group);
    n.hint = fields.get("hint").and_then(Value::as_str).map(str::to_owned);
    n.actions = fields.get("actions").and_then(|a| Vec::deserialize(a).ok()).unwrap_or_default();
    n.native = fields.get("native").and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
    am::meets_criteria(&n, Rules { prune_wrappers: true })
}

#[cfg(test)]
#[path = "hidden_regions_tests.rs"]
mod tests;
