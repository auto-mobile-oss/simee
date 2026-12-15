//! Baselines for the accessibility audit (#672): the findings a screen had when someone accepted
//! it, and a compare that reports only what is new since. A finding is the same finding when its
//! [`fingerprint`](super::audit::fingerprint) is, so a re-read of an unchanged screen is all
//! `unchanged`, and a moved or relabeled element is one `fixed` and one `new`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::audit::{Finding, Rule, Severity};

/// One recorded finding: enough to say what a later compare found fixed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub fingerprint: String,
    pub rule: Rule,
    pub node: String,
    pub message: String,
}

impl Entry {
    pub fn of(f: &Finding) -> Entry {
        Entry { fingerprint: f.fingerprint.clone(), rule: f.rule, node: f.node.clone(), message: f.message.clone() }
    }
}

/// A compare's outcome.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Diff {
    /// In the run and not in the baseline.
    pub new: Vec<Finding>,
    /// In the baseline and not in the run.
    pub fixed: Vec<Entry>,
    /// In both.
    pub unchanged: usize,
}

/// What a baseline keeps of a run: one entry per distinct fingerprint, in finding order.
pub fn record(findings: &[Finding]) -> Vec<Entry> {
    let mut seen = BTreeSet::new();
    findings.iter().filter(|f| seen.insert(f.fingerprint.as_str())).map(Entry::of).collect()
}

/// A run against a baseline.
pub fn compare(findings: &[Finding], baseline: &[Entry]) -> Diff {
    let known: BTreeSet<&str> = baseline.iter().map(|e| e.fingerprint.as_str()).collect();
    let now: BTreeSet<&str> = findings.iter().map(|f| f.fingerprint.as_str()).collect();
    let new = findings.iter().filter(|f| !known.contains(f.fingerprint.as_str())).cloned().collect();
    let fixed = baseline.iter().filter(|e| !now.contains(e.fingerprint.as_str())).cloned().collect();
    Diff { new, fixed, unchanged: now.intersection(&known).count() }
}

/// What makes a run fail (`fail_on`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailOn {
    /// Any error finding.
    Error,
    /// Any warning or error; an info finding passes.
    Warning,
    Never,
}

impl FailOn {
    pub fn parse(s: &str) -> Result<FailOn, String> {
        match s {
            "error" => Ok(FailOn::Error),
            "warning" => Ok(FailOn::Warning),
            "never" => Ok(FailOn::Never),
            other => Err(format!("unknown fail_on `{other}` (error, warning or never)")),
        }
    }

    /// Whether `findings` pass: none at or above this level.
    pub fn passes<'a>(self, findings: impl IntoIterator<Item = &'a Finding>) -> bool {
        match self {
            FailOn::Never => true,
            FailOn::Warning => !findings.into_iter().any(|f| f.severity <= Severity::Warning),
            FailOn::Error => !findings.into_iter().any(|f| f.severity == Severity::Error),
        }
    }
}

#[cfg(test)]
#[path = "audit_baseline_tests.rs"]
mod tests;
