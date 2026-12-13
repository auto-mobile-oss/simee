use super::*;
use sim_a11y::{A11yNode, Bounds, Role, ax, uiautomator};

const FORM_ANDROID: &str = include_str!("../../sim-a11y/testdata/a11y-uiautomator-api36-form.xml");
const FORM_IOS: &str = include_str!("../../sim-a11y/testdata/a11y-ax-form-ios27.2.json");

struct Fake {
    tree: A11yNode,
    scale: Option<f64>,
    frame: Frame,
    reads: usize,
    captures: usize,
}

impl Target for Fake {
    fn read(&mut self, _: Option<&str>) -> Result<Reading, String> {
        self.reads += 1;
        Ok(Reading { tree: self.tree.clone(), source: "fake", scale: None })
    }

    fn capture(&mut self) -> Result<Frame, String> {
        self.captures += 1;
        Ok(self.frame.clone())
    }

    fn scale(&mut self) -> Option<f64> {
        self.scale
    }
}

fn white(width: u32, height: u32) -> Frame {
    Frame { width, height, rgba: (0..width * height).flat_map(|_| [255, 255, 255, 255]).collect() }
}

fn android() -> Fake {
    Fake {
        tree: uiautomator::parse(FORM_ANDROID).expect("dump"),
        scale: Some(420.0 / 160.0),
        frame: white(1080, 2400),
        reads: 0,
        captures: 0,
    }
}

fn ios() -> Fake {
    Fake {
        tree: ax::convert(&serde_json::from_str(FORM_IOS).expect("json"), 3.0),
        scale: Some(3.0),
        frame: white(1206, 2622),
        reads: 0,
        captures: 0,
    }
}

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("simee-a11y-audit-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn nodes(r: &Value, key: &str) -> Vec<String> {
    r[key].as_array().expect("list").iter().map(|f| f["node"].as_str().expect("node").to_owned()).collect()
}

#[test]
fn an_audit_without_a_baseline_fails_on_errors_and_lists_each_rule() {
    let r = run(&mut android(), &json!({"device": "x"}), &dir("plain")).expect("audit");
    assert_eq!(r["passed"], false);
    assert_eq!(r["fail_on"], "error");
    assert_eq!(r["summary"]["missing-content-description"], 2);
    assert_eq!(r["summary"]["touch-target-too-small"], 1);
    assert_eq!(r["summary"]["unlabeled-form-input"], 1);
    assert_eq!(r["summary"]["insufficient-contrast"], 0);
    assert!(r.get("baseline_diff").is_none());
    // Warnings alone pass by default and fail with fail_on warning.
    let only = json!({"rules": ["touch-target-too-small"]});
    assert_eq!(run(&mut android(), &only, &dir("w")).expect("audit")["passed"], true);
    assert_eq!(
        run(&mut android(), &json!({"rules": ["touch-target-too-small"], "fail_on": "warning"}), &dir("w")).expect("audit")["passed"],
        false
    );
    assert_eq!(run(&mut android(), &json!({"fail_on": "never"}), &dir("w")).expect("audit")["passed"], true);
}

#[test]
fn both_platforms_give_the_same_three_problems() {
    for mut d in [android(), ios()] {
        let r = run(&mut d, &json!({}), &dir("both")).expect("audit");
        let rules: Vec<_> =
            r["findings"].as_array().expect("findings").iter().map(|f| f["rule"].as_str().expect("rule").to_owned()).collect();
        for rule in ["missing-content-description", "touch-target-too-small", "unlabeled-form-input"] {
            assert!(rules.iter().any(|r| r == rule), "{rule} in {rules:?}");
        }
    }
}

#[test]
fn a_recorded_baseline_makes_a_compare_pass_until_something_new_appears() {
    let d = dir("compare");
    let record = run(&mut android(), &json!({"baseline": "home", "mode": "record"}), &d).expect("record");
    assert_eq!((record["passed"].as_bool(), record["baseline"]["mode"].as_str()), (Some(true), Some("record")));
    let same = run(&mut android(), &json!({"baseline": "home"}), &d).expect("compare");
    assert_eq!(same["passed"], true);
    assert_eq!(same["baseline_diff"]["new"], json!([]));
    assert_eq!(same["baseline_diff"]["unchanged"], 4);
    // A new unlabeled button is the only new finding, and it fails the compare.
    let mut worse = android();
    let mut extra = A11yNode::new(Role::Button);
    extra.id = "9".into();
    extra.actions = vec!["click".into()];
    extra.bounds = Some(Bounds { x: 0, y: 9000, width: 400, height: 400 });
    worse.tree.children.push(extra);
    let r = run(&mut worse, &json!({"baseline": "home", "mode": "compare"}), &d).expect("compare");
    assert_eq!(r["passed"], false);
    assert_eq!(nodes(&r["baseline_diff"], "new"), ["9"]);
    assert_eq!(r["baseline_diff"]["unchanged"], 4);
    // Fixing what the baseline holds shows as fixed.
    let mut fixed = android();
    fixed.tree = A11yNode::new(Role::Application);
    let r = run(&mut fixed, &json!({"baseline": "home"}), &d).expect("compare");
    assert_eq!((r["passed"].as_bool(), r["baseline_diff"]["fixed"].as_array().map(Vec::len)), (Some(true), Some(4)));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_compare_with_no_baseline_is_refused_before_the_device_is_read() {
    let mut d = android();
    let why = run(&mut d, &json!({"baseline": "nope"}), &dir("none")).expect_err("no baseline");
    assert!(why.contains("nope") && why.contains("mode record"), "{why}");
    assert_eq!(d.reads, 0);
}

#[test]
fn contrast_is_judged_per_element_on_the_screenshot_taken_with_the_tree() {
    let mut d = android();
    let mut frame = white(400, 160);
    for x0 in (0..4).map(|i| 10 + i * 24) {
        for y in 50..82 {
            for x in x0..x0 + 16 {
                if !(54..78).contains(&y) || !(x0 + 4..x0 + 12).contains(&x) {
                    let i = ((y * 400 + x) * 4) as usize;
                    frame.rgba[i..i + 3].copy_from_slice(&[0x99, 0x99, 0x99]);
                }
            }
        }
    }
    let mut label = A11yNode::new(Role::Text);
    label.id = "0.0".into();
    label.label = Some("Faint".into());
    label.bounds = Some(Bounds { x: 0, y: 30, width: 130, height: 72 });
    let mut root = A11yNode::new(Role::Application);
    root.children = vec![label];
    (d.tree, d.frame, d.scale) = (root, frame, Some(3.0));
    let r = run(&mut d, &json!({"rules": ["insufficient-contrast"]}), &dir("contrast")).expect("audit");
    assert_eq!(d.captures, 1);
    assert_eq!(nodes(&r, "findings"), ["0.0"]);
    assert_eq!(r["findings"][0]["contrast"]["foreground"], "#999999");
    assert_eq!(r["passed"], false);
    // Without the rule there is no screenshot.
    let mut d = android();
    run(&mut d, &json!({"rules": ["unlabeled-form-input"]}), &dir("contrast")).expect("audit");
    assert_eq!(d.captures, 0);
}

#[test]
fn parameters_are_checked() {
    for (p, needle) in [
        (json!({"rules": ["bogus"]}), "bogus"),
        (json!({"rules": []}), "at least one"),
        (json!({"rules": "x"}), "list"),
        (json!({"mode": "record"}), "needs `baseline`"),
        (json!({"baseline": "a", "mode": "bad"}), "unknown mode"),
        (json!({"baseline": "../x"}), "baseline name"),
        (json!({"fail_on": "loud"}), "fail_on"),
        (json!({"display": "carplay"}), "carplay"),
    ] {
        let why = options(&p).expect_err("refused");
        assert!(why.contains(needle), "{p}: {why}");
    }
    assert!(options(&json!({"baseline": "home.v2_a-b"})).is_ok());
}

#[test]
fn a_damaged_baseline_is_named() {
    let d = dir("damaged");
    std::fs::create_dir_all(&d).expect("dir");
    std::fs::write(d.join("bad.json"), "{").expect("write");
    let why = run(&mut android(), &json!({"baseline": "bad"}), &d).expect_err("damaged");
    assert!(why.contains("damaged"), "{why}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_method_table_says_where_each_platform_reads() {
    let row = crate::METHODS.iter().find(|(n, ..)| *n == "a11y_audit").expect("a11y_audit is a method");
    assert!(row.1.starts_with("device") && row.1.contains("iOS: set?, backend?"), "{}", row.1);
    assert!(row.2.contains("Android: stock path only") && row.2.contains("#2104"), "{}", row.2);
    assert_eq!(crate::backend::help("a11y_audit"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
}

#[test]
fn a_narrowed_compare_never_calls_the_other_rules_fixed() {
    let d = dir("narrow");
    run(&mut android(), &json!({"baseline": "all", "mode": "record"}), &d).expect("record");
    let r = run(&mut android(), &json!({"baseline": "all", "rules": ["touch-target-too-small"]}), &d).expect("compare");
    assert_eq!(r["baseline_diff"]["fixed"], json!([]));
    assert_eq!((r["baseline_diff"]["unchanged"].as_u64(), r["passed"].as_bool()), (Some(1), Some(true)));
    assert_eq!(r["summary"], json!({"touch-target-too-small": 1}));
    // A narrowed record, then a full compare: the rules it never ran aren't new.
    run(&mut android(), &json!({"baseline": "few", "mode": "record", "rules": ["touch-target-too-small"]}), &d).expect("record");
    let r = run(&mut android(), &json!({"baseline": "few"}), &d).expect("compare");
    assert_eq!((r["baseline_diff"]["new"].clone(), r["baseline_diff"]["unchanged"].as_u64()), (json!([]), Some(1)));
    assert_eq!(r["baseline"]["rules"], json!(["touch-target-too-small"]));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rules_left_out_for_want_of_a_scale_are_not_compared() {
    let d = dir("noscale");
    run(&mut android(), &json!({"baseline": "all", "mode": "record"}), &d).expect("record");
    let mut blind = android();
    blind.scale = None;
    let r = run(&mut blind, &json!({"baseline": "all"}), &d).expect("compare");
    // Only the label rule ran with the rules that need no scale: its two findings are unchanged and nothing is called fixed.
    assert_eq!(r["baseline_diff"]["fixed"], json!([]));
    assert_eq!(r["baseline_diff"]["unchanged"], 2);
    assert_eq!(r["summary"], json!({"missing-content-description": 2, "duplicate-label": 0, "missing-heading": 0, "focus-order": 0}));
    let skipped: Vec<_> = r["not_evaluated"].as_array().expect("list").iter().map(|n| n["rule"].as_str().expect("rule")).collect();
    assert!(skipped.contains(&"touch-target-too-small"), "{skipped:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn reserved_and_uppercase_names_are_refused() {
    for name in ["con", "NUL", "aux.txt", "com1", "LPT9", "prn"] {
        assert!(valid_name(name).is_err(), "{name}");
    }
    for name in ["com", "com10", "console", "lpt0", "home"] {
        assert!(valid_name(name).is_ok(), "{name}");
    }
}

#[test]
fn a_platform_with_no_headings_leaves_missing_heading_out_of_the_summary_even_with_a_scale() {
    let section = |i: i32| {
        let text = |id: &str, y: i32| {
            let mut n = A11yNode::new(Role::Text);
            n.id = id.into();
            n.label = Some(id.into());
            n.bounds = Some(Bounds { x: 0, y, width: 400, height: 40 });
            n
        };
        let mut g = A11yNode::new(Role::Group);
        g.id = format!("0.{i}");
        g.children = vec![text(&format!("a{i}"), i * 100), text(&format!("b{i}"), i * 100 + 50)];
        g
    };
    let mut d = android();
    d.tree = A11yNode::new(Role::Application);
    d.tree.id = "0".into();
    d.tree.children = (0..3).map(section).collect();
    assert!(d.scale.is_some());
    let r = run(&mut d, &json!({}), &dir("noheading")).expect("audit");
    assert!(r["summary"].get("missing-heading").is_none(), "{}", r["summary"]);
    let skipped: Vec<_> = r["not_evaluated"].as_array().expect("list").iter().map(|n| n["rule"].as_str().expect("rule")).collect();
    assert!(skipped.contains(&"missing-heading"), "{skipped:?}");
}
