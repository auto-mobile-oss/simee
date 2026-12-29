//! `a11y_tree` and `a11y_element` (#671): a device's accessibility tree from the host, with no
//! agent in the app.
//!
//! The readers are the backends': iOS's is observe's in-device helper (`backend` native, the
//! default, #2746) or `sim_coresim::Device::accessibility_tree` (the host's accessibility
//! translator, `backend` stock), Android's is simee's UI server
//! (`backend` native, the default, #5160: the one `observe` runs, or one started for the read) or
//! `uiautomator dump` over adb (`backend` stock, about 2 s).
//! Each gives the shared [`A11yNode`] tree in `screen` pixels, and everything else here is the
//! same for both: the node budget, the interactive filter, the flat form and the hit-test, so a
//! test drives it with a fake [`Target`].

use std::time::Instant;

use serde_json::{Value, json};
use sim_a11y::{self as a11y, A11yNode};

use crate::params::{need_f64, opt_bool, opt_u64, str_param};

/// The nodes returned when `max_nodes` isn't given: what an agent can read without drowning.
pub const DEFAULT_MAX_NODES: usize = 2000;
/// The most `max_nodes` takes.
pub const MAX_NODES: usize = 50_000;

/// One read of a device's screen.
pub struct Reading {
    pub tree: A11yNode,
    /// What read it: `axserver` (iOS's in-device helper), `ax` (iOS's accessibility translator),
    /// `uiautomator` (Android's dump) or `uiautomation` (Android's UI server, #2114).
    pub source: &'static str,
    /// Pixels per point the tree was scaled by (iOS); `None` where the source is in pixels.
    pub scale: Option<f64>,
    /// The ids of the elements another window is drawn over, for `a11y_audit`; `None` where the
    /// reader can't say.
    pub covered: Option<std::collections::HashSet<String>>,
}

/// What one device gives the a11y methods.
pub trait Target {
    /// The tree now, of the app named by `app` when the platform can pick one.
    fn read(&mut self, app: Option<&str>) -> Result<Reading, String>;
}

/// The `display` parameter: the tree is the main screen's. Another display is refused, not
/// answered with the wrong screen.
pub fn check_display(p: &Value) -> Result<(), String> {
    match str_param(p, "display") {
        None | Some("main") => Ok(()),
        Some(other) => Err(format!("a11y reads the main display; `{other}` isn't supported yet")),
    }
}

/// `max_nodes`: at least 1, at most [`MAX_NODES`], by default [`DEFAULT_MAX_NODES`].
pub fn max_nodes(p: &Value) -> Result<usize, String> {
    match opt_u64(p, "max_nodes") {
        None => Ok(DEFAULT_MAX_NODES),
        Some(n) if (1..=MAX_NODES as u64).contains(&n) => Ok(n as usize),
        Some(n) => Err(format!("`max_nodes` must be 1 to {MAX_NODES}, not {n}")),
    }
}

/// What `a11y_tree` makes of its parameters: flat, interactive only and the node budget.
pub(crate) fn options(p: &Value) -> Result<(bool, bool, usize), String> {
    check_display(p)?;
    Ok((opt_bool(p, "flat")?.unwrap_or(false), opt_bool(p, "interactive_only")?.unwrap_or(false), max_nodes(p)?))
}

/// Runs `method` (`a11y_tree` or `a11y_element`) on `target`.
pub fn run(target: &mut dyn Target, method: &str, p: &Value) -> Result<Value, String> {
    check_display(p)?;
    match method {
        "a11y_tree" => tree(target, p),
        "a11y_element" => element(target, p),
        other => Err(format!("`{other}` isn't an accessibility method")),
    }
}

fn read(target: &mut dyn Target, app: Option<&str>) -> Result<(Reading, u128), String> {
    let started = Instant::now();
    let reading = target.read(app)?;
    Ok((reading, started.elapsed().as_millis()))
}

fn tree(target: &mut dyn Target, p: &Value) -> Result<Value, String> {
    let (flat, interactive, budget) = options(p)?;
    let (Reading { mut tree, source, scale, .. }, read_ms) = read(target, str_param(p, "app"))?;
    if interactive {
        a11y::retain_interactive(&mut tree);
    }
    let mut result = json!({"source": source, "read_ms": read_ms});
    if let Some(scale) = scale {
        result["scale"] = json!(scale);
    }
    if flat && interactive {
        // The flat form drops the containers that were kept only to lead to a control, so only the
        // controls count toward the budget (#4190): the first `budget` in reading order.
        let mut list = a11y::flatten(&tree);
        list.retain(|f| f.node.is_interactive());
        let found = list.len();
        list.truncate(budget);
        result["total"] = json!(found);
        result["truncated"] = json!(found - list.len());
        result["nodes"] = json!(list.len());
        result["elements"] = serde_json::to_value(list).map_err(|e| e.to_string())?;
        return Ok(result);
    }
    result["total"] = json!(tree.count());
    result["truncated"] = json!(a11y::trim(&mut tree, budget));
    if flat {
        let list = a11y::flatten(&tree);
        result["nodes"] = json!(list.len());
        result["elements"] = serde_json::to_value(list).map_err(|e| e.to_string())?;
    } else {
        result["nodes"] = json!(tree.count());
        result["tree"] = serde_json::to_value(&tree).map_err(|e| e.to_string())?;
    }
    Ok(result)
}

fn pixel(p: &Value, key: &str) -> Result<i32, String> {
    let v = need_f64(p, key)?;
    if !v.is_finite() || v.abs() > f64::from(i32::MAX) {
        return Err(format!("`{key}` is out of range"));
    }
    Ok(v.round() as i32)
}

fn element(target: &mut dyn Target, p: &Value) -> Result<Value, String> {
    let (x, y) = (pixel(p, "x")?, pixel(p, "y")?);
    let (Reading { tree, source, .. }, read_ms) = read(target, str_param(p, "app"))?;
    let mut result = json!({"source": source, "read_ms": read_ms, "x": x, "y": y});
    match a11y::hit(&tree, x, y) {
        Some(path) => {
            let (element, ancestors) = path.split_last().expect("a hit holds at least the root");
            let (cx, cy) = element.bounds.map_or((x, y), |b| b.center());
            result["element"] = serde_json::to_value(element.without_children()).map_err(|e| e.to_string())?;
            result["center"] = json!({"x": cx, "y": cy});
            result["ancestors"] = Value::Array(
                ancestors
                    .iter()
                    .map(|a| serde_json::to_value(a.without_children()).map_err(|e| e.to_string()))
                    .collect::<Result<_, _>>()?,
            );
        }
        None => {
            result["element"] = Value::Null;
            result["ancestors"] = json!([]);
        }
    }
    Ok(result)
}

/// Narrows an Android dump to `app`'s windows.
pub fn select_app(tree: &mut A11yNode, app: Option<&str>) -> Result<(), String> {
    let Some(app) = app else { return Ok(()) };
    a11y::retain_package(tree, app).map_err(|seen| {
        format!("`{app}` has no window on screen (showing: {})", if seen.is_empty() { "nothing".to_string() } else { seen.join(", ") })
    })
}

#[cfg(test)]
mod tests {
    use sim_a11y::{ax, uiautomator};

    use super::*;

    const FORM_ANDROID: &str = include_str!("../../sim-a11y/testdata/a11y-uiautomator-api36-form.xml");
    const FORM_IOS: &str = include_str!("../../sim-a11y/testdata/a11y-ax-form-ios27.2.json");

    /// A device that answers with a fixed tree, and counts its reads.
    struct Fake {
        tree: A11yNode,
        reads: usize,
        asked: Vec<Option<String>>,
    }

    impl Target for Fake {
        fn read(&mut self, app: Option<&str>) -> Result<Reading, String> {
            self.reads += 1;
            self.asked.push(app.map(str::to_string));
            let mut tree = self.tree.clone();
            select_app(&mut tree, app)?;
            Ok(Reading { tree, source: "fake", scale: Some(3.0), covered: None })
        }
    }

    fn android() -> Fake {
        Fake { tree: uiautomator::parse(FORM_ANDROID).expect("dump"), reads: 0, asked: vec![] }
    }

    fn ios() -> Fake {
        Fake { tree: ax::convert(&serde_json::from_str(FORM_IOS).expect("json"), 3.0), reads: 0, asked: vec![] }
    }

    #[test]
    fn tree_is_nested_by_default_with_its_cost() {
        let mut d = android();
        let r = run(&mut d, "a11y_tree", &json!({"device": "x"})).expect("tree");
        assert_eq!((r["nodes"].as_u64(), r["truncated"].as_u64(), r["source"].as_str()), (Some(9), Some(0), Some("fake")));
        assert_eq!(r["scale"], 3.0);
        assert!(r["read_ms"].is_u64());
        assert_eq!(r["tree"]["role"], "application");
        assert_eq!(r["tree"]["children"][0]["children"][0]["id"], "0.0.0");
        assert!(r.get("elements").is_none());
    }

    #[test]
    fn flat_lists_each_element_with_its_parent() {
        let r = run(&mut ios(), "a11y_tree", &json!({"flat": true})).expect("flat");
        let list = r["elements"].as_array().expect("elements");
        assert_eq!(list.len(), 7);
        assert_eq!(r["nodes"], 7);
        assert_eq!(list[1]["parent"], "0");
        assert_eq!(list[1]["role"], "heading");
        assert!(list[1].get("children").is_none());
        assert!(r.get("tree").is_none());
    }

    #[test]
    fn interactive_only_flat_drops_the_text_and_the_containers() {
        let r = run(&mut ios(), "a11y_tree", &json!({"flat": true, "interactive_only": true})).expect("flat");
        let roles: Vec<_> = r["elements"].as_array().expect("present").iter().map(|e| e["role"].as_str().expect("present")).collect();
        assert_eq!(roles, ["button", "button", "text_field", "switch"]);
        let nested = run(&mut ios(), "a11y_tree", &json!({"interactive_only": true})).expect("tree");
        assert_eq!(nested["tree"]["role"], "application", "the path to a control is kept");
        assert_eq!(nested["nodes"], 5);
    }

    #[test]
    fn a_tree_past_the_budget_is_trimmed_and_says_how_much() {
        let r = run(&mut android(), "a11y_tree", &json!({"max_nodes": 4})).expect("tree");
        assert_eq!((r["nodes"].as_u64(), r["truncated"].as_u64(), r["total"].as_u64()), (Some(4), Some(5), Some(9)));
        assert!(run(&mut android(), "a11y_tree", &json!({"max_nodes": 0})).is_err());
        assert!(run(&mut android(), "a11y_tree", &json!({"max_nodes": 50001})).is_err());
    }

    #[test]
    fn flat_interactive_only_counts_only_the_controls_toward_the_budget() {
        // #4190: the containers kept to lead to a control used to fill the budget and then be
        // dropped from the list, leaving too few controls or none.
        for (mut device, controls) in [(ios(), ["button", "button", "text_field", "switch"].as_slice()), (android(), &[][..])] {
            let all = run(&mut device, "a11y_tree", &json!({"flat": true, "interactive_only": true})).expect("all");
            let found = all["nodes"].as_u64().expect("nodes");
            assert!(found >= 3, "{all}");
            assert_eq!((all["total"].as_u64(), all["truncated"].as_u64()), (Some(found), Some(0)));
            let r = run(&mut device, "a11y_tree", &json!({"flat": true, "interactive_only": true, "max_nodes": 3})).expect("three");
            let roles: Vec<_> = r["elements"].as_array().expect("elements").iter().map(|e| e["role"].clone()).collect();
            assert_eq!(roles, all["elements"].as_array().expect("elements")[..3].iter().map(|e| e["role"].clone()).collect::<Vec<_>>());
            assert_eq!((r["nodes"].as_u64(), r["total"].as_u64(), r["truncated"].as_u64()), (Some(3), Some(found), Some(found - 3)));
            if !controls.is_empty() {
                assert_eq!(roles, controls[..3]);
            }
        }
    }

    #[test]
    fn app_narrows_the_android_windows_and_is_refused_when_not_on_screen() {
        let mut d = android();
        assert!(run(&mut d, "a11y_tree", &json!({"app": "dev.simee.a11yperf"})).is_ok());
        let why = run(&mut d, "a11y_tree", &json!({"app": "com.nope"})).expect_err("no window");
        assert!(why.contains("com.nope") && why.contains("dev.simee.a11yperf"), "{why}");
        assert_eq!(d.asked, [Some("dev.simee.a11yperf".to_string()), Some("com.nope".to_string())]);
    }

    #[test]
    fn element_hits_the_control_under_the_pixel_and_names_its_ancestors() {
        let mut d = ios();
        // The "S" button: 80,170 30x30 points, 3x.
        let r = run(&mut d, "a11y_element", &json!({"x": 285, "y": 555})).expect("element");
        assert_eq!(r["element"]["label"], "S");
        assert_eq!(r["center"], json!({"x": 285, "y": 555}));
        let ancestors = r["ancestors"].as_array().expect("present");
        assert_eq!(ancestors.len(), 1);
        assert_eq!(ancestors[0]["role"], "application");
        assert!(r["element"].get("children").is_none());
        assert_eq!(d.reads, 1);
    }

    #[test]
    fn element_answers_the_original_of_a_row_ios_lists_twice() {
        // #4453: the later sibling is on top, and marked as the earlier one's copy.
        let row = |key: &str, copy_of: Option<&str>| {
            let mut n = A11yNode::new(sim_a11y::Role::Button);
            n.label = Some("Display".into());
            n.bounds = Some(sim_a11y::Bounds { x: 0, y: 100, width: 300, height: 60 });
            n.native.insert("key".into(), json!(key));
            if let Some(o) = copy_of {
                n.native.insert(sim_a11y::ios_dupes::DUPLICATE_OF.into(), json!(o));
            }
            n
        };
        let mut root = A11yNode::new(sim_a11y::Role::Application);
        root.bounds = Some(sim_a11y::Bounds { x: 0, y: 0, width: 400, height: 800 });
        root.children = vec![row("original", None), row("copy", Some("original"))];
        let mut d = Fake { tree: root, reads: 0, asked: vec![] };
        let r = run(&mut d, "a11y_element", &json!({"x": 100, "y": 130})).expect("element");
        assert_eq!(r["element"]["native"]["key"], "original");
    }

    #[test]
    fn element_center_taps_what_it_names() {
        // Tapping the returned center lands on the same element.
        let mut d = android();
        let first = run(&mut d, "a11y_element", &json!({"x": 100, "y": 700})).expect("element");
        assert_eq!(first["element"]["label"], "Toggle me");
        let (x, y) = (first["center"]["x"].as_i64().expect("present"), first["center"]["y"].as_i64().expect("present"));
        let again = run(&mut d, "a11y_element", &json!({"x": x, "y": y})).expect("again");
        assert_eq!(again["element"]["id"], first["element"]["id"]);
    }

    #[test]
    fn element_off_the_screen_is_null_not_an_error() {
        let r = run(&mut android(), "a11y_element", &json!({"x": 5000, "y": 5})).expect("element");
        assert!(r["element"].is_null());
        assert_eq!(r["ancestors"], json!([]));
        assert!(run(&mut android(), "a11y_element", &json!({"x": 1})).is_err());
    }

    #[test]
    fn another_display_is_refused_before_any_read() {
        let mut d = android();
        let why = run(&mut d, "a11y_tree", &json!({"display": "carplay"})).expect_err("refused");
        assert!(why.contains("carplay"), "{why}");
        assert_eq!(d.reads, 0);
        assert!(run(&mut d, "a11y_tree", &json!({"display": "main"})).is_ok());
    }

    #[test]
    fn the_method_table_describes_both_methods_for_both_platforms() {
        for name in ["a11y_tree", "a11y_element"] {
            let row = crate::METHODS.iter().find(|(n, ..)| *n == name).unwrap_or_else(|| panic!("{name} is a method"));
            assert!(row.1.starts_with("device"), "{name}: {}", row.1);
        }
    }
}
