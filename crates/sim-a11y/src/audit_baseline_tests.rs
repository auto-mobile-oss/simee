use super::*;
use crate::audit::{audit, evaluate};
use crate::{A11yNode, Bounds, Role, ax, uiautomator};

const FORM_API36: &str = include_str!("../testdata/a11y-uiautomator-api36-form.xml");
const FORM_IOS: &str = include_str!("../testdata/a11y-ax-form-ios27.2.json");

fn android() -> A11yNode {
    uiautomator::parse(FORM_API36).expect("form dump")
}

fn ios() -> A11yNode {
    ax::convert(&serde_json::from_str(FORM_IOS).expect("ax json"), 3.0)
}

#[test]
fn fingerprints_are_stable_across_reads() {
    let a = audit(&android(), Some(2.625));
    let b = audit(&android(), Some(2.625));
    let prints: Vec<_> = a.findings.iter().map(|f| f.fingerprint.as_str()).collect();
    assert_eq!(prints, b.findings.iter().map(|f| f.fingerprint.as_str()).collect::<Vec<_>>());
    assert!(prints.iter().all(|p| p.len() == 32));
}

#[test]
fn a_compare_against_its_own_baseline_finds_nothing_new() {
    let (findings, _) = evaluate(&android(), Some(2.625));
    let base = record(&findings);
    assert_eq!(base.len(), findings.len());
    let d = compare(&findings, &base);
    assert_eq!((d.new.len(), d.fixed.len(), d.unchanged), (0, 0, findings.len()));
}

#[test]
fn only_a_new_finding_is_new_and_a_repaired_one_is_fixed() {
    let (findings, _) = evaluate(&ios(), Some(3.0));
    let base = record(&findings);
    // Drop a button's problems and add a new unlabeled one.
    let mut screen = ios();
    screen.children.pop();
    let mut extra = A11yNode::new(Role::Button);
    extra.id = "9".into();
    extra.actions = vec!["press".into()];
    extra.bounds = Some(Bounds { x: 0, y: 9000, width: 300, height: 300 });
    screen.children.push(extra);
    let (now, _) = evaluate(&screen, Some(3.0));
    let d = compare(&now, &base);
    assert_eq!(d.new.iter().map(|f| f.node.as_str()).collect::<Vec<_>>(), ["9"]);
    assert!(!d.fixed.is_empty());
    assert_eq!(d.unchanged + d.fixed.len(), base.len());
}

#[test]
fn a_duplicate_fingerprint_is_recorded_once() {
    let (findings, _) = evaluate(&android(), Some(2.625));
    let doubled: Vec<_> = findings.iter().chain(&findings).cloned().collect();
    assert_eq!(record(&doubled).len(), record(&findings).len());
}

#[test]
fn fail_on_picks_the_severity_that_fails() {
    let (findings, _) = evaluate(&android(), Some(2.625));
    let warnings: Vec<_> = findings.iter().filter(|f| f.severity == Severity::Warning).collect();
    assert!(!warnings.is_empty());
    assert!(FailOn::Error.passes(warnings.iter().copied()));
    assert!(!FailOn::Warning.passes(warnings.iter().copied()));
    assert!(!FailOn::Error.passes(&findings));
    assert!(FailOn::Never.passes(&findings));
    assert!(FailOn::Warning.passes(&[]));
    assert_eq!(FailOn::parse("warning"), Ok(FailOn::Warning));
    assert!(FailOn::parse("loud").is_err());
}
