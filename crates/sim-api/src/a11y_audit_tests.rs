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
        Ok(Reading { tree: self.tree.clone(), source: "fake", scale: None, covered: None })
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

fn dir(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-a11y-audit-{tag}"))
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
        (json!({"level": "a"}), "unknown level"),
        (json!({"region": "all"}), "region"),
        (json!({"region": {"x": 0, "y": 0, "width": 0, "height": 5}}), "got 0x5"),
        (json!({"region": {"x": 0, "y": 0, "width": 5}}), "`height`"),
        (json!({"region": {"x": 0, "y": 0, "width": 5, "height": 5, "z": 1}}), "unknown field `z`"),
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
    assert!(row.1.starts_with("device") && row.1.contains("backend?(auto|native|stock); Android:"), "{}", row.1);
    assert!(
        row.2.contains("with backend stock `uiautomator dump`") && row.2.contains("simee's UI server") && row.2.contains("#2114"),
        "{}",
        row.2
    );
    assert_eq!(
        crate::backend::help("a11y_audit"),
        Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
    );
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

/// Hollow-box letters in `#767676` (4.54:1 on white: passes AA's 4.5, fails AAA's 7) under one label.
fn gray_text() -> Fake {
    let mut d = android();
    let mut frame = white(400, 160);
    for x0 in (0..4).map(|i| 10 + i * 24) {
        for y in 50..82 {
            for x in x0..x0 + 16 {
                if !(54..78).contains(&y) || !(x0 + 4..x0 + 12).contains(&x) {
                    let i = ((y * 400 + x) * 4) as usize;
                    frame.rgba[i..i + 3].copy_from_slice(&[0x76, 0x76, 0x76]);
                }
            }
        }
    }
    let mut label = A11yNode::new(Role::Text);
    label.id = "0.0".into();
    label.label = Some("Gray".into());
    label.bounds = Some(Bounds { x: 0, y: 30, width: 130, height: 72 });
    let mut root = A11yNode::new(Role::Application);
    root.id = "0".into();
    root.children = vec![label];
    (d.tree, d.frame, d.scale) = (root, frame, Some(3.0));
    d
}

#[test]
fn level_aaa_fails_text_that_passes_aa_on_each_platform() {
    let p = |level: &str| json!({"rules": ["insufficient-contrast"], "level": level});
    let mut d = gray_text();
    let aa = run(&mut d, &p("aa"), &dir("level")).expect("aa");
    assert!(aa["findings"].as_array().expect("list").is_empty(), "{aa}");
    assert_eq!((aa["level"].as_str(), aa["passed"].as_bool()), (Some("aa"), Some(true)));
    // The default is aa.
    let none = run(&mut d, &json!({"rules": ["insufficient-contrast"]}), &dir("level")).expect("default");
    assert_eq!(none["level"], "aa");
    let aaa = run(&mut d, &p("aaa"), &dir("level")).expect("aaa");
    assert_eq!(nodes(&aaa, "findings"), ["0.0"]);
    assert_eq!((aaa["findings"][0]["criterion"].as_str(), aaa["findings"][0]["contrast"]["required"].as_f64()), (Some("1.4.6"), Some(7.0)));
    assert_eq!(aaa["passed"], false);
    // The same tree and pixels read as an iOS tree give the same answer.
    let mut i = ios();
    (i.tree, i.frame, i.scale) = (d.tree.clone(), d.frame.clone(), Some(3.0));
    let aaa = run(&mut i, &p("aaa"), &dir("level")).expect("ios aaa");
    assert_eq!(nodes(&aaa, "findings"), ["0.0"]);
}

#[test]
fn region_audits_the_elements_that_share_area_with_it_on_each_platform() {
    for (name, mut d) in [("android", android()), ("ios", ios())] {
        let all = run(
            &mut d,
            &json!({"rules": ["missing-content-description", "touch-target-too-small", "unlabeled-form-input"]}),
            &dir("region"),
        )
        .expect("audit");
        let ids = nodes(&all, "findings");
        assert!(ids.len() >= 3, "{name}: {all}");
        let tree = d.tree.clone();
        let mut flat = Vec::new();
        sim_a11y::audit::collect(&tree, &mut flat);
        let bounds = |id: &str| flat.iter().find(|n| n.id == id).and_then(|n| n.bounds).expect("bounds");
        // A region over one finding's element, a pixel inside its top left corner.
        let b = bounds(&ids[0]);
        let region = json!({"x": b.x, "y": b.y, "width": 1, "height": 1});
        let r = run(
            &mut d,
            &json!({"region": region, "rules": ["missing-content-description", "touch-target-too-small", "unlabeled-form-input"]}),
            &dir("region"),
        )
        .expect("region");
        let got = nodes(&r, "findings");
        assert!(got.contains(&ids[0]), "{name}: {r}");
        assert!(got.len() < ids.len(), "{name}: the region left out the other elements: {r}");
        for id in &got {
            assert!(bounds(id).intersects(&Bounds { x: b.x, y: b.y, width: 1, height: 1 }), "{name}: {id}");
        }
        assert_eq!(r["region"], region);
        // Touching an edge is not overlap: a region that begins where the element ends.
        let edge = json!({"x": b.x + b.width, "y": b.y, "width": 1, "height": 1});
        let r = run(&mut d, &json!({"region": edge, "rules": ["missing-content-description"]}), &dir("region")).expect("edge");
        assert!(!nodes(&r, "findings").contains(&ids[0]), "{name}: {r}");
        // A region off the screen audits nothing.
        let r = run(&mut d, &json!({"region": {"x": 100000, "y": 100000, "width": 5, "height": 5}}), &dir("region")).expect("off");
        assert!(r["findings"].as_array().expect("list").is_empty(), "{name}: {r}");
        assert_eq!(r["passed"], true);
    }
}

#[test]
fn partial_overlap_audits_the_whole_element_and_a_compare_judges_only_the_region() {
    let mut d = android();
    let base = dir("region-compare");
    let rules = json!(["missing-content-description", "touch-target-too-small", "unlabeled-form-input"]);
    let rec = run(&mut d, &json!({"rules": rules, "baseline": "b", "mode": "record"}), &base).expect("record");
    assert_eq!(rec["passed"], true);
    let all = run(&mut d, &json!({"rules": rules}), &base).expect("all");
    let first = nodes(&all, "findings")[0].clone();
    let mut flat = Vec::new();
    sim_a11y::audit::collect(&d.tree, &mut flat);
    let b = flat.iter().find(|n| n.id == first).and_then(|n| n.bounds).expect("bounds");
    // The region covers only the bottom right pixel of the element; the finding is still whole.
    let region = json!({"x": b.x + b.width - 1, "y": b.y + b.height - 1, "width": 50, "height": 50});
    let r = run(&mut d, &json!({"rules": rules, "region": region, "baseline": "b"}), &base).expect("compare");
    assert!(nodes(&r, "findings").contains(&first), "{r}");
    // Nothing changed: nothing is new, and the findings outside the region are not called fixed.
    assert!(r["baseline_diff"]["new"].as_array().expect("new").is_empty(), "{r}");
    assert!(r["baseline_diff"]["fixed"].as_array().expect("fixed").is_empty(), "{r}");
    assert_eq!(r["passed"], true);
}

#[test]
fn a_baseline_recorded_under_a_region_is_compared_only_inside_it() {
    let mut d = android();
    let base = dir("rec-region");
    let rules = json!(["missing-content-description", "touch-target-too-small", "unlabeled-form-input"]);
    let all = run(&mut d, &json!({"rules": rules}), &base).expect("all");
    let first = nodes(&all, "findings")[0].clone();
    let mut flat = Vec::new();
    let tree = d.tree.clone();
    sim_a11y::audit::collect(&tree, &mut flat);
    let b = flat.iter().find(|n| n.id == first).and_then(|n| n.bounds).expect("bounds");
    let region = json!({"x": b.x, "y": b.y, "width": 1, "height": 1});
    run(&mut d, &json!({"rules": rules, "region": region, "baseline": "r", "mode": "record"}), &base).expect("record");
    // Full screen against the region's baseline: what lies outside it isn't new.
    let r = run(&mut d, &json!({"rules": rules, "baseline": "r"}), &base).expect("compare");
    assert!(r["baseline_diff"]["new"].as_array().expect("new").is_empty(), "{r}");
    assert_eq!(r["passed"], true);
    // A different region is judged inside the overlap only: here none.
    let far = json!({"x": 100000, "y": 100000, "width": 5, "height": 5});
    let r = run(&mut d, &json!({"rules": rules, "region": far, "baseline": "r"}), &base).expect("compare");
    assert!(r["baseline_diff"]["fixed"].as_array().expect("fixed").is_empty(), "{r}");
}

#[test]
fn a_baseline_recorded_at_aaa_is_not_compared_for_contrast_at_aa() {
    let mut d = gray_text();
    let base = dir("rec-level");
    let p = |level: &str, mode: Option<&str>| {
        let mut p = json!({"rules": ["insufficient-contrast"], "level": level, "baseline": "l"});
        if let Some(m) = mode {
            p["mode"] = json!(m);
        }
        p
    };
    let rec = run(&mut d, &p("aaa", Some("record")), &base).expect("record");
    assert_eq!(rec["findings"].as_array().expect("list").len(), 1);
    let r = run(&mut d, &p("aa", None), &base).expect("compare at aa");
    assert!(r["baseline_diff"]["fixed"].as_array().expect("fixed").is_empty(), "{r}");
    assert_eq!(r["baseline"]["rules"], json!([]));
    // At the recorded level the same compare sees the finding unchanged.
    let r = run(&mut d, &p("aaa", None), &base).expect("compare at aaa");
    assert_eq!(r["baseline_diff"]["unchanged"], 1, "{r}");
}

const SERVER: &str = sim_android::a11y::SOURCE_SERVER;

/// A [`Fake`] that says which reader it is.
struct Sourced(Fake, &'static str);

impl Target for Sourced {
    fn read(&mut self, app: Option<&str>) -> Result<Reading, String> {
        self.0.read(app).map(|r| Reading { source: self.1, ..r })
    }

    fn capture(&mut self) -> Result<Frame, String> {
        self.0.capture()
    }

    fn scale(&mut self) -> Option<f64> {
        self.0.scale()
    }
}

/// The recorded editing frame with a window above the keyboard (as the status bar is).
fn tree_with_a_window_above_the_keyboard() -> (A11yNode, usize) {
    let line = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl").lines().nth(2).expect("the editing frame");
    let frame = sim_a11y::wire::ObserveFrame::from_value(&serde_json::from_str(line).expect("json")).expect("frame");
    let mut tree = frame.a11y_tree(0, Some(36));
    let keyboard = tree.children.iter().position(sim_a11y::is_keyboard_window).expect("Gboard's window");
    let mut above = tree.children[0].clone();
    above.native.remove("window_kind");
    tree.children.push(above);
    sim_a11y::finish(&mut tree, false);
    (tree, keyboard)
}

/// #2114 review: dropping the keyboard leaves the other windows' ids as `a11y_tree` gives them.
#[test]
fn a_finding_after_the_keyboard_is_dropped_has_its_a11y_tree_id() {
    let (tree, keyboard) = tree_with_a_window_above_the_keyboard();
    let top = format!("0.{}", tree.children.len() - 1);
    let mut d = Sourced(Fake { tree: tree.clone(), scale: Some(2.0), frame: white(720, 1280), reads: 0, captures: 0 }, SERVER);
    let r = run(&mut d, &json!({"rules": ["touch-target-too-small"], "fail_on": "never"}), &dir("kb-ids")).expect("audit");
    let ids = nodes(&r, "findings");
    assert!(ids.iter().any(|n| n.starts_with(&format!("{top}."))), "a finding in the window above the keyboard: {ids:?}");
    for id in &ids {
        assert!(!id.starts_with(&format!("0.{keyboard}.")), "{id}");
        let found = sim_a11y::find(&tree, id).unwrap_or_else(|| panic!("{id} resolves in a11y_tree"));
        assert_eq!(found.id, *id);
    }
}

/// #2114 review: only Android's UI server marks a window as the keyboard's and is audited without
/// it; iOS's tree marks it the same way and keeps its keys.
#[test]
fn an_ios_keyboard_is_audited_and_an_android_one_is_not() {
    let (tree, keyboard) = tree_with_a_window_above_the_keyboard();
    let in_keyboard = |r: &Value| nodes(r, "findings").iter().filter(|n| n.starts_with(&format!("0.{keyboard}."))).count();
    let p = json!({"rules": ["touch-target-too-small"], "fail_on": "never"});
    let audit = |source| {
        let mut d = Sourced(Fake { tree: tree.clone(), scale: Some(2.0), frame: white(720, 1280), reads: 0, captures: 0 }, source);
        run(&mut d, &p, &dir("kb-ios")).expect("audit")
    };
    assert!(in_keyboard(&audit("axserver")) > 20, "iOS keeps the keyboard's findings");
    assert_eq!(in_keyboard(&audit(SERVER)), 0, "Android drops them");
}

/// #2114 review: a read through simee's UI server holds every window. Chrome's address bar with
/// Gboard up (recorded on API 36): the keyboard's keys are left out, as AutoMobile's audit leaves
/// out input-method nodes, unless `include_keyboard` asks for them.
#[test]
fn the_keyboard_is_left_out_of_an_audit_unless_asked_for() {
    let line = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl").lines().nth(2).expect("the editing frame");
    let frame = sim_a11y::wire::ObserveFrame::from_value(&serde_json::from_str(line).expect("json")).expect("frame");
    let tree = frame.a11y_tree(0, Some(36));
    let keyboard = tree.children.iter().position(sim_a11y::is_keyboard_window).expect("Gboard's window");
    let in_keyboard = |r: &Value| nodes(r, "findings").iter().filter(|n| n.starts_with(&format!("0.{keyboard}"))).count();
    let fake = || Sourced(Fake { tree: tree.clone(), scale: Some(2.0), frame: white(720, 1280), reads: 0, captures: 0 }, SERVER);
    let p = json!({"rules": ["touch-target-too-small"], "fail_on": "never"});
    let left_out = run(&mut fake(), &p, &dir("kb")).expect("audit");
    assert_eq!(in_keyboard(&left_out), 0, "{left_out}");
    assert!(left_out["summary"]["touch-target-too-small"].as_u64().expect("count") > 0, "Chrome's own small targets stay");
    let mut p = p;
    p["include_keyboard"] = json!(true);
    let all = run(&mut fake(), &p, &dir("kb")).expect("audit");
    assert!(in_keyboard(&all) > 20, "Gboard's keys: {all}");
    assert!(options(&json!({"include_keyboard": "yes"})).is_err());
}

/// #5138: the keyboard is out of the tree, and its pixels are still in the screenshot.
#[test]
fn text_behind_the_keyboard_is_not_evaluated_for_contrast() {
    let (tree, _) = tree_with_a_window_above_the_keyboard();
    struct Covering(Sourced, Option<std::collections::HashSet<String>>);
    impl Target for Covering {
        fn read(&mut self, app: Option<&str>) -> Result<Reading, String> {
            self.0.read(app).map(|r| Reading { covered: self.1.clone(), ..r })
        }
        fn capture(&mut self) -> Result<Frame, String> {
            self.0.capture()
        }
        fn scale(&mut self) -> Option<f64> {
            self.0.scale()
        }
    }
    let audit = |source, covered| {
        let d = Sourced(Fake { tree: tree.clone(), scale: Some(2.0), frame: white(720, 1280), reads: 0, captures: 0 }, source);
        let p = json!({"rules": ["insufficient-contrast"], "fail_on": "never"});
        run(&mut Covering(d, covered), &p, &dir("kb-contrast")).expect("audit")["not_evaluated"].to_string()
    };
    fn ids(n: &A11yNode) -> Vec<String> {
        std::iter::once(n.id.clone()).chain(n.children.iter().flat_map(ids)).collect()
    }
    let all = || Some(ids(&tree).into_iter().collect());
    assert!(audit(SERVER, all()).contains("under the keyboard or another window"));
    assert!(!audit(SERVER, Some(Default::default())).contains("keyboard"));
    // A dump that couldn't ask the window manager says so; iOS's reader has nothing to say.
    assert!(audit(sim_android::a11y::SOURCE_DUMP, None).contains("isn't known"));
    assert!(!audit("axserver", None).contains("keyboard"));
}
