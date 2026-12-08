#![allow(clippy::unwrap_used)]

use super::report::*;
use super::spec::Engine;

fn f(e: Engine, sev: Severity, step: u32, place: &str) -> Finding {
    Finding::new(e, sev, Some(step), place, &format!("{place} differs"))
}

fn cell(id: &str, findings: Vec<Finding>, aa: Option<Vec<Finding>>) -> CellInput {
    CellInput { id: id.into(), baseline: Some("a".into()), ran: true, findings, aa }
}

#[test]
fn floor_demotes_only_its_own_places() {
    let aa = vec![f(Engine::Pixels, Severity::Change, 2, "region:10,20")];
    let r = Report::build(
        "r",
        "a",
        vec![cell(
            "b",
            vec![f(Engine::Pixels, Severity::Change, 2, "region:10,20"), f(Engine::Pixels, Severity::Change, 3, "region:10,20")],
            Some(aa),
        )],
        None,
        vec![],
    );
    let c = &r.cells[0];
    assert!(c.flaky);
    assert_eq!(c.status, CellStatus::Differs);
    let sev: Vec<_> = c.findings.iter().map(|x| (x.step, x.severity)).collect();
    assert_eq!(sev, [(Some(3), Severity::Change), (Some(2), Severity::Noise)]);
    assert_eq!(r.noise["b"].by_engine[&Engine::Pixels], 1);
    let places = &r.noise["b"].places;
    assert_eq!((places[0].engine, places[0].step, places[0].place.as_str()), (Engine::Pixels, Some(2), "region:10,20"));
}

#[test]
fn all_noise_is_same() {
    let aa = vec![f(Engine::Tree, Severity::Change, 1, "n")];
    let r = Report::build("r", "a", vec![cell("b", vec![f(Engine::Tree, Severity::Break, 1, "n")], Some(aa))], None, vec![]);
    assert_eq!(r.cells[0].status, CellStatus::Same);
    assert_eq!(r.outcome, Outcome::Same);
}

#[test]
fn findings_sort_most_severe_first_then_step() {
    let r = Report::build(
        "r",
        "a",
        vec![cell(
            "b",
            vec![
                f(Engine::Tree, Severity::Change, 1, "x"),
                f(Engine::Traffic, Severity::Break, 7, "y"),
                f(Engine::Tree, Severity::Break, 2, "z"),
            ],
            Some(vec![]),
        )],
        None,
        vec![],
    );
    let steps: Vec<_> = r.cells[0].findings.iter().map(|x| x.step.unwrap()).collect();
    assert_eq!(steps, [2, 7, 1]);
    assert_eq!(r.outcome, Outcome::Differs);
}

#[test]
fn a_single_repeat_says_the_floor_is_unmeasured() {
    let r = Report::build("r", "a", vec![cell("b", vec![], None)], None, vec!["timing: x".into()]);
    assert_eq!(r.unmeasured.len(), 2);
    assert!(r.unmeasured[1].contains("b ran once"));
    assert!(!r.cells[0].flaky);
}

#[test]
fn too_many_flaky_cells_is_inconclusive() {
    let aa = || Some(vec![f(Engine::Tree, Severity::Change, 1, "n")]);
    let cells = || vec![cell("b", vec![f(Engine::Tree, Severity::Change, 4, "q")], aa()), cell("c", vec![], aa())];
    assert_eq!(Report::build("r", "a", cells(), Some(1), vec![]).outcome, Outcome::Inconclusive);
    assert_eq!(Report::build("r", "a", cells(), Some(2), vec![]).outcome, Outcome::Differs);
    assert_eq!(Report::build("r", "a", cells(), None, vec![]).outcome, Outcome::Differs);
}

#[test]
fn a_cell_that_did_not_run_claims_nothing() {
    let input = CellInput { id: "t".into(), ran: false, ..Default::default() };
    let r = Report::build("r", "a", vec![input], Some(0), vec!["timing: host verdict hold during t".into()]);
    assert_eq!(r.cells[0].status, CellStatus::NotRun);
    assert_eq!(r.outcome, Outcome::Incomplete);
}

#[test]
fn a_missing_cell_beside_a_clean_one_is_still_incomplete() {
    let missing = CellInput { id: "t".into(), ran: false, ..Default::default() };
    let r = Report::build("r", "a", vec![cell("b", vec![], Some(vec![])), missing], None, vec![]);
    assert_eq!(r.outcome, Outcome::Incomplete);
    assert_eq!(r.to_json()["outcome"], "incomplete");
}

#[test]
fn each_cell_names_its_own_baseline() {
    let mut ios = cell("ios27", vec![], Some(vec![]));
    ios.baseline = Some("ios26".into());
    let base = CellInput { id: "a".into(), ran: true, aa: Some(vec![]), ..Default::default() };
    let r = Report::build("r", "a", vec![base, cell("b", vec![], Some(vec![])), ios], None, vec![]);
    let j = r.to_json();
    assert!(j["cells"][0].get("baseline").is_none());
    assert_eq!(j["cells"][1]["baseline"], "a");
    assert_eq!(j["cells"][2]["baseline"], "ios26");
}

#[test]
fn findings_tie_break_on_place() {
    let r = Report::build(
        "r",
        "a",
        vec![cell("b", vec![f(Engine::Tree, Severity::Change, 1, "z"), f(Engine::Tree, Severity::Change, 1, "m")], Some(vec![]))],
        None,
        vec![],
    );
    let places: Vec<_> = r.cells[0].findings.iter().map(|x| x.place.as_str()).collect();
    assert_eq!(places, ["m", "z"]);
}

#[test]
fn a_flaky_cell_names_its_unstable_places_in_json() {
    let aa = vec![f(Engine::Tree, Severity::Change, 4, "id/clock")];
    let r = Report::build("r", "a", vec![cell("b", vec![], Some(aa))], None, vec![]);
    let j = r.to_json();
    assert_eq!(j["noise"]["b"]["by_engine"]["tree"], 1);
    assert_eq!(j["noise"]["b"]["places"][0], serde_json::json!({"engine": "tree", "step": 4, "place": "id/clock"}));
    let back: Report = serde_json::from_value(j).unwrap();
    assert_eq!(back, r);
}

#[test]
fn json_shape() {
    let mut x = f(Engine::Traffic, Severity::Break, 7, "POST host/pair");
    x.label = Some("local_network".into());
    x.evidence = vec!["b/0/7/flows.json".into()];
    let r = Report::build("diff-1", "a", vec![cell("b", vec![x], Some(vec![]))], None, vec![]);
    let j = r.to_json();
    assert_eq!(j["baseline"], "a");
    assert_eq!(j["outcome"], "differs");
    let fi = &j["cells"][0]["findings"][0];
    assert_eq!(fi["engine"], "traffic");
    assert_eq!(fi["severity"], "break");
    assert_eq!(fi["step"], 7);
    assert_eq!(fi["label"], "local_network");
    assert_eq!(fi["place"], "POST host/pair");
    assert_eq!(j["cells"][0]["status"], "differs");
}
