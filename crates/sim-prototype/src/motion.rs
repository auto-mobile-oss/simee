//! Motion and choreography rules over the walked nodes, in AutoMobile's `prototypeMotionErrors`
//! order: `press` needs a pressable node (`prototypeMotionV3.ts`), a zoomable image cannot also
//! have `onDoubleTap` (`prototypeMotionV2.ts`) and no staggered child waits longer than 600 ms
//! (`prototypeChoreography.ts`). The attention loop rule (`widgets.rs`) runs between the first
//! two; `semantic.rs` places the calls.

use crate::validate::{Failure, Located, fail};
use serde_json::{Map, Value};

type Raw = Map<String, Value>;

const MAX_DELAY_MS: f64 = 600.0;

const PRESSABLE: [&str; 11] =
    ["button", "iconButton", "fab", "chip", "listItem", "switch", "checkbox", "radioGroup", "segmentedButton", "select", "menu"];

fn record(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

/// `press` animates a pressed node, so the node must be pressable: a pressable type or a tap,
/// long press or double tap handler.
pub(crate) fn press_error(nodes: &[Located<'_>]) -> Failure {
    nodes.iter().find_map(|Located { value, path }| {
        let handled = ["onTap", "onLongPress", "onDoubleTap"]
            .iter()
            .any(|key| value.get(*key).and_then(Value::as_array).is_some_and(|a| !a.is_empty()));
        let pressable = value.get("type").and_then(Value::as_str).is_some_and(|t| PRESSABLE.contains(&t));
        (value.contains_key("press") && !pressable && !handled).then(|| fail(format!("{path}.press"), "press requires a pressable node"))
    })
}

/// A zoomable image claims the double tap, so it cannot also run `onDoubleTap`.
pub(crate) fn zoomable_error(nodes: &[Located<'_>]) -> Failure {
    nodes.iter().find_map(|Located { value, path }| {
        let image = value.get("type").and_then(Value::as_str) == Some("image");
        (image && value.contains_key("zoomable") && value.contains_key("onDoubleTap"))
            .then(|| fail(format!("{path}.zoomable"), "A zoomable image cannot also have onDoubleTap"))
    })
}

/// How many steps after the first enter the child at `index` of `count` waits, by stagger order.
fn stagger_rank(index: usize, count: usize, order: &str) -> f64 {
    let (index, count) = (index as f64, count as f64);
    match order {
        "reverse" => count - 1.0 - index,
        "center" => ((2.0 * index - (count - 1.0)).abs() / 2.0).floor(),
        _ => index,
    }
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

/// The longest wait any staggered child of `node` has: its own `transition.delayMs` plus its
/// stagger rank times `ms`. Only `visibleWhen` children count, in layout order, and a literal
/// `repeat` multiplies them; a data-bound repeat has no static count, so the device clamps it.
fn longest_stagger_delay(node: &Raw, stagger: &Raw) -> f64 {
    let children: Vec<&Raw> = node
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|c| c.contains_key("visibleWhen"))
        .collect();
    let instances = record(node.get("repeat")).and_then(|r| r.get("items")).and_then(Value::as_array).map_or(1, Vec::len);
    let count = children.len() * instances;
    let ms = number(stagger.get("ms"));
    let order = stagger.get("order").and_then(Value::as_str).unwrap_or("forward");
    let own: Vec<f64> = children.iter().map(|child| number(record(child.get("transition")).and_then(|t| t.get("delayMs")))).collect();
    (0..count).map(|index| stagger_rank(index, count, order) * ms + own[index % children.len()]).fold(0.0, f64::max)
}

/// The cross-field limit the contract cannot express: no child waits longer than 600 ms in all.
pub(crate) fn choreography_error(nodes: &[Located<'_>]) -> Failure {
    nodes.iter().find_map(|Located { value, path }| {
        let stagger = record(value.get("stagger"))?;
        (longest_stagger_delay(value, stagger) > MAX_DELAY_MS)
            .then(|| fail(format!("{path}.stagger"), format!("Stagger and transition delays add up to more than {MAX_DELAY_MS} ms")))
    })
}
