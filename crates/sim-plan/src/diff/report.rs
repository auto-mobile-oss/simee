//! The report of a differential run: findings with a severity, per cell, the A/A noise floor and
//! what was not measured (docs/research/differential-testing.md "The report").
//!
//! A difference is a finding only if it exceeds what the same cell shows against itself. A cell's
//! A/A diff (its repeats against each other) is its floor: findings in a place the floor names drop
//! to [`Severity::Noise`], and a cell with a non-empty floor is reported `flaky`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::spec::Engine;

/// How much a finding matters, most severe first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// A step failed, a crash, a request failed.
    Break,
    /// A difference a person must look at.
    Change,
    /// Within the A/A floor: listed, collapsed.
    Noise,
}

/// One difference between a cell and its baseline (or between two repeats of one cell).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub engine: Engine,
    pub severity: Severity,
    /// The plan step, when the difference belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    pub summary: String,
    /// A stable name for where it is (a node's identifier, a region, `POST host/path`): the floor
    /// matches findings to its own by engine, step and place.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    /// A machine label, such as `local_network`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Paths of the stored artifacts that show it, `<cell>/<repeat>/<step>/...`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

impl Finding {
    pub fn new(engine: Engine, severity: Severity, step: Option<u32>, place: &str, summary: &str) -> Finding {
        Finding { engine, severity, step, summary: summary.to_string(), place: place.to_string(), label: None, evidence: Vec::new() }
    }

    fn key(&self) -> (Engine, Option<u32>, &str) {
        (self.engine, self.step, &self.place)
    }
}

/// The places a cell's repeats disagree about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoiseFloor {
    places: BTreeSet<(Engine, Option<u32>, String)>,
    by_engine: BTreeMap<Engine, usize>,
}

impl NoiseFloor {
    /// The floor of a cell from the findings of its A/A diff.
    pub fn from_aa(aa: &[Finding]) -> NoiseFloor {
        let mut f = NoiseFloor::default();
        for x in aa {
            f.places.insert((x.engine, x.step, x.place.clone()));
            *f.by_engine.entry(x.engine).or_default() += 1;
        }
        f
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The floor as the report names it: counts per engine and every unstable place.
    pub fn to_report(&self) -> CellNoise {
        CellNoise {
            by_engine: self.by_engine.clone(),
            places: self
                .places
                .iter()
                .map(|(engine, step, place)| NoisePlace { engine: *engine, step: *step, place: place.clone() })
                .collect(),
        }
    }

    pub fn covers(&self, f: &Finding) -> bool {
        let (e, s, p) = f.key();
        self.places.contains(&(e, s, p.to_string()))
    }

    /// Findings in a floor place become noise; the rest are kept as they are.
    pub fn apply(&self, findings: Vec<Finding>) -> Vec<Finding> {
        findings
            .into_iter()
            .map(|mut f| {
                if self.covers(&f) {
                    f.severity = Severity::Noise;
                }
                f
            })
            .collect()
    }
}

/// A cell's status in the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    /// Nothing above noise.
    Same,
    /// At least one finding above noise.
    Differs,
    /// The cell did not run, so nothing is claimed about it.
    NotRun,
}

/// One place a cell's repeats disagreed about: what "mask this node" acts on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoisePlace {
    pub engine: Engine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    pub place: String,
}

/// A flaky cell's floor: the unstable places, and how many findings each engine's A/A diff had.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellNoise {
    pub by_engine: BTreeMap<Engine, usize>,
    pub places: Vec<NoisePlace>,
}

/// The run's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Same,
    Differs,
    /// A cell did not run, so the run can't say the app is the same everywhere. Ranks above
    /// `differs`: a gate reading `same` never sees a run with a missing cell, and a baseline that
    /// never booted makes every other cell's findings meaningless.
    Incomplete,
    /// More cells were flaky than `max_flaky_cells`: the differences can't be trusted.
    Inconclusive,
}

/// What a cell's diffs produced, as the API hands them over.
#[derive(Clone, Debug, Default)]
pub struct CellInput {
    pub id: String,
    /// The baseline this cell is diffed against (`Spec::baseline_for`); `None` for a baseline.
    pub baseline: Option<String>,
    /// False when the cell never ran (a host verdict, a boot failure): the reason is in `unmeasured`.
    pub ran: bool,
    /// The cell against its baseline. Empty for the baseline itself.
    pub findings: Vec<Finding>,
    /// The cell's repeats against each other; `None` when the run had one repeat.
    pub aa: Option<Vec<Finding>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellReport {
    pub id: String,
    /// The baseline this cell was diffed against; absent for a baseline itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    pub status: CellStatus,
    /// The cell's repeats disagreed (its A/A diff isn't empty).
    pub flaky: bool,
    /// Most severe first, then by step.
    pub findings: Vec<Finding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub run: String,
    /// The primary baseline (`Spec::baseline`); each cell names the one it was diffed against.
    pub baseline: String,
    pub outcome: Outcome,
    pub cells: Vec<CellReport>,
    /// Per flaky cell, the floor that was subtracted.
    pub noise: BTreeMap<String, CellNoise>,
    /// What this run could not measure, each with its reason.
    pub unmeasured: Vec<String>,
}

impl Report {
    /// Builds the report: subtracts each cell's floor, orders findings, and decides the outcome
    /// (`inconclusive` when more than `max_flaky_cells` cells are flaky, `incomplete` when a cell did
    /// not run).
    pub fn build(run: &str, baseline: &str, cells: Vec<CellInput>, max_flaky_cells: Option<u32>, mut unmeasured: Vec<String>) -> Report {
        let mut out = Vec::new();
        let mut noise = BTreeMap::new();
        for c in cells {
            if !c.ran {
                out.push(CellReport { id: c.id, baseline: c.baseline, status: CellStatus::NotRun, flaky: false, findings: Vec::new() });
                continue;
            }
            let floor = match &c.aa {
                Some(aa) => NoiseFloor::from_aa(aa),
                None => {
                    unmeasured.push(format!("noise floor: {} ran once, so its A/A diff is unmeasured", c.id));
                    NoiseFloor::default()
                }
            };
            let mut findings = floor.apply(c.findings);
            findings.sort_by_key(|a| (a.severity, a.step, a.engine, a.place.clone()));
            let differs = findings.iter().any(|f| f.severity != Severity::Noise);
            if !floor.is_empty() {
                noise.insert(c.id.clone(), floor.to_report());
            }
            out.push(CellReport {
                id: c.id,
                baseline: c.baseline,
                status: if differs { CellStatus::Differs } else { CellStatus::Same },
                flaky: !floor.is_empty(),
                findings,
            });
        }
        let flaky = out.iter().filter(|c| c.flaky).count();
        let outcome = if max_flaky_cells.is_some_and(|m| flaky > m as usize) {
            Outcome::Inconclusive
        } else if out.iter().any(|c| c.status == CellStatus::NotRun) {
            Outcome::Incomplete
        } else if out.iter().any(|c| c.status == CellStatus::Differs) {
            Outcome::Differs
        } else {
            Outcome::Same
        };
        Report { run: run.to_string(), baseline: baseline.to_string(), outcome, cells: out, noise, unmeasured }
    }

    /// The report as the JSON the API answers and the file holds.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}
