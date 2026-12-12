//! `tooling_cleanup` (#864): a cleanup's plan as data, and the token that binds a deletion to the
//! plan a person reviewed. Pure: `sim-api` reads the host and does the work.
//!
//! A plan is the candidates one set of options yields, in the order they run (least destructive
//! first). Its token is a hash of the options and of what each candidate is and where it is (not
//! of sizes or ages, which drift), so `dry_run: false` with a token runs the candidates that were reviewed (the plan saved
//! under that token, which must hash to it) and never others; a token nothing matches re-plans
//! and runs nothing.

use std::fmt::Write;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a candidate's step does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Punch holes in the zero runs of an image's files: nothing is lost, space comes back.
    Compact,
    /// Remove a directory.
    Delete,
    /// Empty some directories and keep them: an iOS device's per-app cache and temp directories.
    Clear,
}

impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Step::Compact => "compact",
            Step::Delete => "delete",
            Step::Clear => "clear",
        }
    }
}

/// The kinds a plan may name, in the order they run: least destructive first.
pub const ORDER: &[&str] = &[
    "system_image_compact",
    "downloads",
    "sim_cache",
    "staged",
    "previous",
    "orphan_avd_dir",
    "golden",
    "renderer",
    "system_image",
    "sim_runtime",
    "avd",
];

/// Inventory kinds a plan never names, whatever the options: an iOS golden (#1100,
/// `crate::ios_golden`) is the device farm clones start from, not an orphan or a cache to clear.
pub const NEVER_PLANNED: &[&str] = &["ios_golden"];

/// Whether a plan may name an item of inventory kind `kind`.
pub fn plannable(kind: &str) -> bool {
    !NEVER_PLANNED.contains(&kind)
}

/// Why an inventory item of a [`NEVER_PLANNED`] kind is kept, for the plan's `kept` list.
pub fn never_planned_why(kind: &str) -> Option<&'static str> {
    (!plannable(kind)).then_some("a golden: farm devices are cloned from it; delete the device itself to drop it")
}

/// One thing a cleanup would change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub step: Step,
    /// An inventory kind, `sim_cache` (an iOS device's caches), or `staged`, `previous` (the rollback copies) and `partial_download`.
    pub kind: String,
    /// What a call's `only` names it by (a package id, an AVD's name, a directory name).
    pub id: String,
    pub path: String,
    /// Bytes the step frees: a deletion's allocated size, a compaction's estimate (`None` when it
    /// wasn't measured).
    pub bytes: Option<u64>,
    /// Why it is offered.
    pub reason: String,
    /// The user's own device (an AVD, or an orphan directory that isn't empty): chosen one by one
    /// by `devices`, never by default.
    pub device: bool,
    /// The package id the policy, pins and lock file know it by (`simee-renderer` for every
    /// renderer revision).
    pub policy_id: String,
    #[serde(default)]
    pub last_used_unix: Option<u64>,
    /// The AVD home of an AVD, orphan or golden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

impl Candidate {
    /// The line the token hashes: what and where, not how big.
    pub fn line(&self) -> String {
        format!("{}\t{}\t{}\t{}", self.step.name(), self.kind, self.id, self.path)
    }

    /// Whether `name` picks this candidate: its id or its path.
    pub fn named(&self, name: &str) -> bool {
        self.id == name || self.path == name
    }
}

/// Sorts a plan into the order its steps run: compactions, then the kinds in [`ORDER`], then by path.
pub fn sort(candidates: &mut [Candidate]) {
    let rank = |c: &Candidate| -> usize {
        let key = if c.step == Step::Compact { "system_image_compact" } else { c.kind.as_str() };
        ORDER.iter().position(|k| *k == key).unwrap_or(ORDER.len())
    };
    candidates.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.path.cmp(&b.path)));
}

/// The token of a plan: 16 hex digits of the SHA-256 of `options` (a canonical line naming what
/// the call asked for) and each candidate's step, kind, id and path, in order.
pub fn token(options: &str, candidates: &[Candidate]) -> String {
    let mut h = Sha256::new();
    h.update(options.as_bytes());
    for c in candidates {
        h.update(b"\n");
        h.update(c.line().as_bytes());
    }
    let mut out = String::new();
    for b in &h.finalize()[..8] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Whether `text` has the shape of a token ([`token`]'s output): safe to use in a file name.
pub fn is_token(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `given` is the token of this plan; the comparison ignores case and whitespace around it.
pub fn token_matches(given: &str, options: &str, candidates: &[Candidate]) -> bool {
    given.trim().eq_ignore_ascii_case(&token(options, candidates))
}

/// The candidates a call runs, from the reviewed plan: every candidate that isn't a device when
/// `only` is absent, else those it names; devices only by name in `devices` (or all of them with
/// `all_devices`). A name that matches nothing in the plan is returned as unknown, never ignored.
pub fn select<'a>(
    plan: &'a [Candidate],
    only: Option<&[String]>,
    devices: &[String],
    all_devices: bool,
) -> (Vec<&'a Candidate>, Vec<String>) {
    let mut unknown = Vec::new();
    for n in only.into_iter().flatten().chain(devices) {
        if !plan.iter().any(|c| c.named(n)) {
            unknown.push(n.clone());
        }
    }
    let picked = plan
        .iter()
        .filter(|c| plannable(&c.kind))
        .filter(|c| {
            if c.device { all_devices || devices.iter().any(|d| c.named(d)) } else { only.is_none_or(|o| o.iter().any(|n| c.named(n))) }
        })
        .collect();
    (picked, unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(step: Step, kind: &str, id: &str, device: bool) -> Candidate {
        Candidate {
            step,
            kind: kind.into(),
            id: id.into(),
            path: format!("/sdk/{kind}/{id}"),
            bytes: Some(10),
            reason: "r".into(),
            device,
            policy_id: id.into(),
            last_used_unix: None,
            home: None,
        }
    }

    #[test]
    fn the_token_follows_what_and_where_but_not_sizes() {
        let a = vec![cand(Step::Delete, "system_image", "x", false)];
        let mut b = a.clone();
        b[0].bytes = Some(99);
        b[0].reason = "other".into();
        assert_eq!(token("o", &a), token("o", &b));
        assert_eq!(token("o", &a).len(), 16);
        assert!(token_matches(&format!(" {} ", token("o", &a).to_uppercase()), "o", &b));
        let mut c = a.clone();
        c.push(cand(Step::Delete, "system_image", "y", false));
        assert_ne!(token("o", &a), token("o", &c), "a new candidate changes it");
        assert_ne!(token("o", &a), token("p", &a), "so do the options");
        let mut d = a.clone();
        d[0].step = Step::Compact;
        assert_ne!(token("o", &a), token("o", &d), "and the step");
    }

    #[test]
    fn plans_run_least_destructive_first() {
        let mut p = vec![
            cand(Step::Delete, "avd", "d", true),
            cand(Step::Delete, "system_image", "i", false),
            cand(Step::Delete, "renderer", "r", false),
            cand(Step::Compact, "system_image", "c", false),
            cand(Step::Delete, "previous", "p", false),
            cand(Step::Delete, "downloads", "w", false),
        ];
        sort(&mut p);
        let kinds: Vec<_> = p.iter().map(|c| (c.step.name(), c.kind.as_str())).collect();
        assert_eq!(
            kinds,
            [
                ("compact", "system_image"),
                ("delete", "downloads"),
                ("delete", "previous"),
                ("delete", "renderer"),
                ("delete", "system_image"),
                ("delete", "avd"),
            ]
        );
    }

    #[test]
    fn devices_are_never_picked_by_default() {
        let plan = vec![
            cand(Step::Delete, "system_image", "i", false),
            cand(Step::Delete, "avd", "Pixel", true),
            cand(Step::Delete, "avd", "Tv", true),
        ];
        let (all, unknown) = select(&plan, None, &[], false);
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["i"]);
        assert!(unknown.is_empty());
        let (one, _) = select(&plan, None, &["Tv".into()], false);
        assert_eq!(one.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["i", "Tv"]);
        let (bulk, _) = select(&plan, Some(&[]), &[], true);
        assert_eq!(bulk.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["Pixel", "Tv"]);
    }

    #[test]
    fn a_golden_is_never_planned_or_picked() {
        assert!(!plannable("ios_golden") && plannable("sim_device") && plannable("golden"));
        assert!(never_planned_why("ios_golden").is_some_and(|w| w.contains("golden")));
        assert_eq!(never_planned_why("sim_runtime"), None);
        // Even a saved plan that names one (an old or edited file) runs nothing for it.
        let plan = vec![cand(Step::Delete, "ios_golden", "G-1", false), cand(Step::Delete, "ios_golden", "G-2", true)];
        let (picked, _) = select(&plan, None, &["G-2".into()], true);
        assert!(picked.is_empty());
    }

    #[test]
    fn a_name_outside_the_plan_is_reported() {
        let plan = vec![cand(Step::Delete, "system_image", "i", false)];
        let (picked, unknown) = select(&plan, Some(&["i".into(), "nope".into()]), &["ghost".into()], false);
        assert_eq!(picked.len(), 1);
        assert_eq!(unknown, ["nope", "ghost"]);
    }
}
