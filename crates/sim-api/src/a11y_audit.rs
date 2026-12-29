//! `a11y_audit` (#672): the WCAG rules over a device's accessibility tree and the screenshot taken
//! with it, with baselines so that only new findings fail.
//!
//! The rules are `sim_a11y::audit` (over the tree) and `sim_core::a11y_contrast` (the pixels
//! inside each text element's bounds); the tree is `a11y_tree`'s reader. Each backend supplies a
//! [`Target`] and [`run`] does the rest the same way for both, so a test drives it with a fake
//! device and a temporary baseline directory.
//!
//! A baseline is a named file of fingerprints under `<state dir>/a11y-baselines/`. `mode: record`
//! writes the run's findings (all of them, not the capped list) and passes; `mode: compare`
//! reports `baseline_diff {new, fixed, unchanged}` and fails on new findings only.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_a11y::Bounds;
use sim_a11y::audit::{self, Finding, Level, NotEvaluated, Rule};
use sim_a11y::audit_baseline::{self as baseline, Entry, FailOn};
use sim_core::frame::Frame;

use crate::a11y::Reading;
use crate::params::str_param;

/// What one device gives the audit.
pub trait Target {
    /// The tree now, of the app named by `app` when the platform can pick one.
    fn read(&mut self, app: Option<&str>) -> Result<Reading, String>;
    /// The screen now.
    fn capture(&mut self) -> Result<Frame, String>;
    /// Pixels per dp/pt where the tree isn't scaled by the reader (Android's density over 160).
    fn scale(&mut self) -> Option<f64>;
}

/// The longest baseline name.
const MAX_NAME: usize = 64;

#[derive(Serialize, Deserialize)]
struct File {
    /// The rules that ran when it was recorded: a compare judges only these. Empty in a file that
    /// predates the field.
    #[serde(default)]
    rules: Vec<Rule>,
    /// The level it was recorded at (`aa` in a file that predates the field): contrast findings
    /// differ by level, so a compare at another level leaves `insufficient-contrast` out.
    #[serde(default = "aa")]
    level: String,
    /// The region it was recorded under, if any: a compare judges only the elements in both regions.
    #[serde(default)]
    region: Option<Bounds>,
    findings: Vec<Entry>,
}

fn aa() -> String {
    Level::Aa.as_str().to_owned()
}

/// The audit's request, checked before the device is touched.
#[derive(Debug, PartialEq)]
pub(crate) struct Options {
    pub rules: Vec<Rule>,
    pub baseline: Option<(String, Mode)>,
    pub fail_on: FailOn,
    pub level: Level,
    pub region: Option<Bounds>,
    /// Audit the software keyboard's window too. Off by default, as AutoMobile's audit leaves out
    /// input-method nodes (`WcagAudit.ts`, `isInputMethodElement`).
    pub include_keyboard: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Record,
    Compare,
}

pub(crate) fn options(p: &Value) -> Result<Options, String> {
    crate::a11y::check_display(p)?;
    let rules = match p.get("rules").filter(|v| !v.is_null()) {
        None => Rule::ALL.to_vec(),
        Some(v) => {
            let names: Vec<&str> = v
                .as_array()
                .ok_or("`rules` is a list of rule names")?
                .iter()
                .map(|n| n.as_str().ok_or("`rules` is a list of rule names"))
                .collect::<Result<_, _>>()?;
            let rules = names
                .iter()
                .map(|n| {
                    Rule::parse(n).ok_or_else(|| {
                        let all: Vec<&str> = Rule::ALL.iter().map(|r| r.as_str()).collect();
                        format!("unknown rule `{n}` ({})", all.join(", "))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            if rules.is_empty() {
                return Err("`rules` names at least one rule; omit it to run all".into());
            }
            rules
        }
    };
    let mode = match str_param(p, "mode") {
        None | Some("compare") => Mode::Compare,
        Some("record") => Mode::Record,
        Some(other) => return Err(format!("unknown mode `{other}` (record or compare)")),
    };
    let baseline = match str_param(p, "baseline") {
        Some(name) => {
            valid_name(name)?;
            Some((name.to_owned(), mode))
        }
        None if str_param(p, "mode").is_some() => return Err("`mode` needs `baseline`, the name to record or compare against".into()),
        None => None,
    };
    let fail_on = FailOn::parse(str_param(p, "fail_on").unwrap_or("error"))?;
    let level = Level::parse(str_param(p, "level").unwrap_or("aa"))?;
    let region = match p.get("region").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(region(v)?),
    };
    let include_keyboard = crate::params::opt_bool(p, "include_keyboard")?.unwrap_or(false);
    Ok(Options { rules, baseline, fail_on, level, region, include_keyboard })
}

/// `region`: `{x, y, width, height}` in the tree's pixels, with a positive width and height.
fn region(v: &Value) -> Result<Bounds, String> {
    const SHAPE: &str = "`region` is {x, y, width, height} in screen pixels, with a width and height over 0";
    let obj = v.as_object().ok_or(SHAPE)?;
    if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "x" | "y" | "width" | "height")) {
        return Err(format!("{SHAPE}: unknown field `{k}`"));
    }
    let get = |k: &str| -> Result<i32, String> {
        obj.get(k)
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| format!("{SHAPE}: `{k}` is missing or not a whole number"))
    };
    let b = Bounds { x: get("x")?, y: get("y")?, width: get("width")?, height: get("height")? };
    if b.width <= 0 || b.height <= 0 {
        return Err(format!("{SHAPE}: got {}x{}", b.width, b.height));
    }
    Ok(b)
}

fn valid_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.')
        && !reserved(name);
    if ok {
        Ok(())
    } else {
        Err(format!("a baseline name is 1 to {MAX_NAME} letters, digits, `-`, `_` or `.`, not starting with `.`: `{name}`"))
    }
}

/// A name Windows keeps for a device (`con`, `nul`, `com1`), with or without an extension.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Where baselines live.
pub(crate) fn store_dir() -> Result<PathBuf, String> {
    crate::state_dir()
        .map(|d| d.join("a11y-baselines"))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

fn file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

fn load(dir: &Path, name: &str) -> Result<File, String> {
    let path = file(dir, name);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("no baseline named `{name}`: record one first with mode record")
        } else {
            format!("can't read baseline `{name}`: {e}")
        }
    })?;
    serde_json::from_str::<File>(&text).map_err(|e| format!("baseline `{name}` is damaged: {e}"))
}

fn save(dir: &Path, name: &str, o: &Options, rules: &[Rule], findings: &[Finding]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let body = serde_json::to_vec_pretty(&File {
        rules: rules.to_vec(),
        level: o.level.as_str().to_owned(),
        region: o.region,
        findings: baseline::record(findings),
    })
    .map_err(|e| e.to_string())?;
    let (path, tmp) = (file(dir, name), dir.join(format!(".{name}.tmp")));
    std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("can't write baseline `{name}`: {e}"))
}

/// [`run`] with baselines in the state directory.
pub fn run_stored(t: &mut dyn Target, p: &Value) -> Result<Value, String> {
    options(p)?;
    run(t, p, &store_dir()?)
}

/// Runs the audit on `t`, reading and writing baselines in `dir`.
pub fn run(t: &mut dyn Target, p: &Value, dir: &Path) -> Result<Value, String> {
    let o = options(p)?;
    // A compare with nothing to compare against fails before the device is read.
    let known = match &o.baseline {
        Some((name, Mode::Compare)) => Some(load(dir, name)?),
        _ => None,
    };
    let Reading { mut tree, source, scale, covered } = t.read(str_param(p, "app"))?;
    // A tree read through Android's UI server holds every window (#2114); the keyboard's keys aren't
    // the app's, so they're left out unless asked for. A dump marks no window's kind, and iOS's
    // trees mark theirs the same way but are audited whole.
    let windows = source == sim_android::a11y::SOURCE_SERVER;
    if !o.include_keyboard && windows {
        sim_a11y::drop_keyboard_windows(&mut tree);
    }
    let scale = scale.or_else(|| t.scale()).filter(|s| s.is_finite() && *s > 0.0);
    let (mut findings, mut not_evaluated) = audit::evaluate(&tree, scale);
    if o.rules.contains(&Rule::InsufficientContrast) {
        let frame = t.capture()?;
        // iOS's keyboard is audited with the app, so only Android's readers have to say.
        let unknown = covered.is_none() && (windows || source == sim_android::a11y::SOURCE_DUMP);
        let (f, n) = sim_core::a11y_contrast::evaluate(&tree, &frame, scale, o.level, &covered.unwrap_or_default());
        findings.extend(f);
        not_evaluated.extend(n);
        if unknown {
            let reason = "whether the keyboard covers some of the text isn't known: a finding there is about its keys".into();
            not_evaluated.push(audit::NotEvaluated { rule: Rule::InsufficientContrast, reason });
        }
    }
    // The rules that ran: asked for, and not left out for want of a scale (or, for `missing-heading`,
    // of a platform that reports headings). Findings, the summary
    // and a baseline's compare cover these and nothing else.
    let ran: Vec<Rule> = o
        .rules
        .iter()
        .copied()
        .filter(|r| (scale.is_some() && *r != Rule::MissingHeading) || !not_evaluated.iter().any(|n| n.rule == *r))
        .collect();
    findings.retain(|f| ran.contains(&f.rule));
    if let Some(region) = &o.region {
        audit::retain_in_region(&mut findings, &tree, region);
    }
    not_evaluated.retain(|n| o.rules.contains(&n.rule));
    // With a region now or when the baseline was recorded, a compare covers the elements in both.
    let inside = match (&o.region, known.as_ref().and_then(|k| k.region)) {
        (None, None) => None,
        (a, b) => {
            let mut ids = audit::nodes_in_region(&tree, a.as_ref().or(b.as_ref()).expect("one is set"));
            if let (Some(_), Some(b)) = (a, b) {
                let rec = audit::nodes_in_region(&tree, &b);
                ids.retain(|i| rec.contains(i));
            }
            Some(ids)
        }
    };
    report(&o, Outcome { source, scale, findings, not_evaluated, ran, inside }, known, dir)
}

/// One audit's outcome before it is compared and shaped.
struct Outcome<'a> {
    source: &'a str,
    scale: Option<f64>,
    findings: Vec<Finding>,
    not_evaluated: Vec<NotEvaluated>,
    /// The rules that ran.
    ran: Vec<Rule>,
    /// With a `region`, the ids of the elements it reaches: a compare judges only those.
    inside: Option<Vec<String>>,
}

fn report(o: &Options, outcome: Outcome<'_>, known: Option<File>, dir: &Path) -> Result<Value, String> {
    let Outcome { source, scale, findings, not_evaluated, ran, inside } = outcome;
    let ran = ran.as_slice();
    // Only the rules that ran now and when the baseline was recorded can say a finding is new or fixed.
    let compared: Vec<Rule> = known.as_ref().map_or_else(Vec::new, |k| {
        ran.iter()
            .copied()
            .filter(|r| k.rules.is_empty() || k.rules.contains(r))
            .filter(|r| *r != Rule::InsufficientContrast || k.level == o.level.as_str())
            .collect()
    });
    let diff = known.as_ref().map(|k| {
        let entries: Vec<Entry> = k
            .findings
            .iter()
            .filter(|e| compared.contains(&e.rule) && inside.as_ref().is_none_or(|ids| ids.contains(&e.node)))
            .cloned()
            .collect();
        let now: Vec<Finding> = findings
            .iter()
            .filter(|f| compared.contains(&f.rule) && inside.as_ref().is_none_or(|ids| ids.contains(&f.node)))
            .cloned()
            .collect();
        baseline::compare(&now, &entries)
    });
    let recorded = match &o.baseline {
        Some((name, Mode::Record)) => {
            save(dir, name, o, ran, &findings)?;
            Some(name.clone())
        }
        _ => None,
    };
    // A record accepts what is on screen; a compare fails on what is new; no baseline, on all.
    let passed = match (&diff, &recorded) {
        (Some(d), _) => o.fail_on.passes(&d.new),
        (None, Some(_)) => true,
        (None, None) => o.fail_on.passes(&findings),
    };
    let capped = audit::cap(findings, not_evaluated);
    let mut r = json!({
        "source": source,
        "passed": passed,
        "level": o.level.as_str(),
        "fail_on": match o.fail_on { FailOn::Error => "error", FailOn::Warning => "warning", FailOn::Never => "never" },
        "findings": capped.findings,
        "summary": capped.summary.iter().filter(|(r, _)| ran.contains(r)).collect::<std::collections::BTreeMap<_, _>>(),
        "not_evaluated": capped.not_evaluated,
    });
    if let Some(b) = &o.region {
        r["region"] = json!({"x": b.x, "y": b.y, "width": b.width, "height": b.height});
    }
    if let Some(s) = scale {
        r["scale"] = json!(s);
    }
    if let Some(t) = &capped.truncated {
        r["truncated"] = serde_json::to_value(t).map_err(|e| e.to_string())?;
    }
    if let (Some((name, _)), Some(d)) = (&o.baseline, &diff) {
        r["baseline"] = json!({"name": name, "mode": "compare", "rules": compared});
        r["baseline_diff"] = json!({"new": d.new, "fixed": d.fixed, "unchanged": d.unchanged});
    }
    if let Some(name) = recorded {
        r["baseline"] = json!({"name": name, "mode": "record"});
    }
    Ok(r)
}

#[cfg(test)]
#[path = "a11y_audit_tests.rs"]
mod tests;
