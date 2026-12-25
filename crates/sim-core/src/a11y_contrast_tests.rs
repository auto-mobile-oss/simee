use super::*;
use sim_a11y::A11yNode;
use sim_a11y::Role;
use sim_a11y::audit::{Level, Severity};

/// A white frame with a line of four hollow-box letters at `(x, 50)`, 32 px tall, in `fg`.
fn frame_with(words: &[(u32, [u8; 3])]) -> Frame {
    let (width, height) = (400, 160);
    let mut f = Frame { width, height, rgba: (0..width * height).flat_map(|_| [255, 255, 255, 255]).collect() };
    for &(x, fg) in words {
        for x0 in (0..4).map(|i| x + i * 24) {
            for y in 50..82 {
                for px in x0..x0 + 16 {
                    if !(54..78).contains(&y) || !(x0 + 4..x0 + 12).contains(&px) {
                        let i = ((y * width + px) * 4) as usize;
                        f.rgba[i..i + 3].copy_from_slice(&fg);
                    }
                }
            }
        }
    }
    f
}

fn label(id: &str, text: &str, x: i32) -> A11yNode {
    let mut n = A11yNode::new(Role::Text);
    n.id = id.into();
    n.label = Some(text.into());
    n.bounds = Some(Bounds { x, y: 30, width: 130, height: 72 });
    n
}

fn screen(children: Vec<A11yNode>) -> A11yNode {
    let mut root = A11yNode::new(Role::Application);
    root.id = "0".into();
    root.bounds = Some(Bounds { x: 0, y: 0, width: 400, height: 160 });
    root.children = children;
    root
}

#[test]
fn faint_text_is_a_finding_on_its_element_and_dark_text_is_not() {
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99]), (210, [0, 0, 0])]);
    let tree = screen(vec![label("0.0", "Faint", 0), label("0.1", "Sharp", 200)]);
    let (found, not) = evaluate(&tree, &frame, Some(3.0), Level::Aa, &HashSet::new());
    assert!(not.is_empty());
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!((f.node.as_str(), f.rule, f.severity, f.criterion), ("0.0", Rule::InsufficientContrast, Severity::Error, "1.4.3"));
    let c = f.contrast.as_ref().expect("measured");
    assert_eq!((c.foreground.as_str(), c.background.as_str(), c.required), ("#999999", "#ffffff", 4.5));
    assert!((c.ratio - 2.85).abs() < 0.05, "{}", c.ratio);
    assert_eq!(f.message, format!("Contrast is {:.2}:1 (minimum: 4.5:1)", c.ratio));
}

#[test]
fn a_fingerprint_is_the_same_on_every_run() {
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99])]);
    let tree = screen(vec![label("0.0", "Faint", 0)]);
    let a = evaluate(&tree, &frame, Some(3.0), Level::Aa, &HashSet::new()).0;
    let b = evaluate(&tree, &frame, Some(3.0), Level::Aa, &HashSet::new()).0;
    assert_eq!(a[0].fingerprint, b[0].fingerprint);
    // A different label is a different element.
    let other = evaluate(&screen(vec![label("0.0", "Other", 0)]), &frame, Some(3.0), Level::Aa, &HashSet::new()).0;
    assert_ne!(a[0].fingerprint, other[0].fingerprint);
}

#[test]
fn a_container_is_judged_through_its_labeled_child_only() {
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99])]);
    let mut group = A11yNode::new(Role::Group);
    group.id = "0.0".into();
    group.label = Some("Row".into());
    group.bounds = Some(Bounds { x: 0, y: 0, width: 400, height: 160 });
    let mut child = label("0.0.0", "Faint", 0);
    child.bounds = Some(Bounds { x: 0, y: 30, width: 130, height: 72 });
    group.children = vec![child];
    let (found, _) = evaluate(&screen(vec![group]), &frame, Some(3.0), Level::Aa, &HashSet::new());
    assert_eq!(found.iter().map(|f| f.node.as_str()).collect::<Vec<_>>(), ["0.0.0"]);
}

#[test]
fn without_a_scale_nothing_is_judged_and_the_rule_says_why() {
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99])]);
    let tree = screen(vec![label("0.0", "Faint", 0)]);
    for scale in [None, Some(0.0), Some(f64::NAN)] {
        let (found, not) = evaluate(&tree, &frame, scale, Level::Aa, &HashSet::new());
        assert!(found.is_empty());
        assert_eq!(not.len(), 1);
        assert_eq!(not[0].rule, Rule::InsufficientContrast);
    }
    assert!(evaluate(&screen(vec![]), &frame, None, Level::Aa, &HashSet::new()).1.is_empty());
}

#[test]
fn elements_off_the_frame_or_without_bounds_are_not_judged() {
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99])]);
    let mut off = label("0.0", "Faint", 0);
    off.bounds = Some(Bounds { x: 900, y: 0, width: 100, height: 100 });
    let mut none = label("0.1", "Faint", 0);
    none.bounds = None;
    let (found, not) = evaluate(&screen(vec![off, none]), &frame, Some(3.0), Level::Aa, &HashSet::new());
    assert!(found.is_empty());
    assert_eq!(not.len(), 1);
    assert!(not[0].reason.contains("1 labeled"), "{}", not[0].reason);
}

#[test]
fn text_passing_aa_fails_aaa_with_its_own_criterion_and_threshold() {
    // #767676 on white is 4.54:1: over AA's 4.5, under AAA's 7.
    let frame = frame_with(&[(10, [0x76, 0x76, 0x76])]);
    let tree = screen(vec![label("0.0", "Gray", 0)]);
    assert!(evaluate(&tree, &frame, Some(3.0), Level::Aa, &HashSet::new()).0.is_empty());
    let (found, _) = evaluate(&tree, &frame, Some(3.0), Level::Aaa, &HashSet::new());
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!((f.criterion, f.contrast.as_ref().map(|c| c.required)), ("1.4.6", Some(7.0)));
    assert_eq!(f.message, format!("Contrast is {:.2}:1 (minimum: 7:1)", f.contrast.as_ref().expect("measured").ratio));
    // The same element is the same finding at both levels.
    let aa =
        evaluate(&screen(vec![label("0.0", "Gray", 0)]), &frame_with(&[(10, [0x99, 0x99, 0x99])]), Some(3.0), Level::Aa, &HashSet::new()).0;
    let aaa =
        evaluate(&screen(vec![label("0.0", "Gray", 0)]), &frame_with(&[(10, [0x99, 0x99, 0x99])]), Some(3.0), Level::Aaa, &HashSet::new())
            .0;
    assert_eq!((aa[0].criterion, aaa[0].criterion), ("1.4.3", "1.4.6"));
    assert_eq!(aa[0].fingerprint, aaa[0].fingerprint);
}

#[test]
fn text_under_another_window_is_counted_and_not_judged() {
    // The same faint line twice; a keyboard covers part of the second.
    let frame = frame_with(&[(10, [0x99, 0x99, 0x99]), (210, [0x99, 0x99, 0x99])]);
    let window = |id: &str, kind: &str, x: i32, children: Vec<A11yNode>| {
        let mut w = screen(children);
        w.id = id.into();
        w.bounds = Some(Bounds { x, y: 0, width: 400 - x, height: 160 });
        w.native.insert("window_kind".into(), serde_json::json!(kind));
        w
    };
    let app = window("0.0", "app", 0, vec![label("0.0.0", "Faint", 0), label("0.0.1", "Behind", 200)]);
    for (kind, judged) in [("keyboard", 1), ("system", 1), ("overlay", 2)] {
        let tree = screen(vec![app.clone(), window("0.1", kind, 300, vec![])]);
        let layer = |kind: &str, x: i32, child| Layer { kind: kind.into(), bounds: Bounds { x, y: 0, width: 400 - x, height: 160 }, child };
        let hidden = covered(&tree, &[layer("app", 0, Some(0)), layer(kind, 300, Some(1))]);
        // Without a tree of its own, only the keyboard is known to draw there.
        let bare = covered(&tree, &[layer("app", 0, Some(0)), layer(kind, 300, None)]);
        assert_eq!(bare.contains("0.0.1"), kind == "keyboard", "{kind}: {bare:?}");
        assert_eq!(hidden.contains("0.0.1"), judged == 1, "{kind}: {hidden:?}");
        assert!(!hidden.contains("0.0.0") && !hidden.contains("0.1"));
        let (found, not) = evaluate(&tree, &frame, Some(3.0), Level::Aa, &hidden);
        assert_eq!(found.len(), judged, "{kind}");
        assert_eq!(not.iter().any(|n| n.reason.starts_with("1 labeled element(s) are under")), judged == 1, "{not:?}");
    }
}
