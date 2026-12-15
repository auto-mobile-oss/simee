//! `insufficient-contrast` for the accessibility audit (#672): [`contrast`]'s estimator run inside
//! each text element's bounds on the screenshot taken with the tree, so a finding names an element
//! (its id, its label, its fingerprint) and not only a box of pixels.
//!
//! An element is judged when it has a label and no labeled descendant: a container named by its
//! children is judged through them. The worst failing region inside its bounds is its finding. An
//! element the estimator finds no text-like region in (an image, a label drawn over a photo) has
//! nothing to judge and no finding, which is what `contrast_check` does with the same pixels.

use sim_a11y::audit::{Contrast, Finding, Level, NotEvaluated, Rule, collect, finding};
use sim_a11y::{A11yNode, Bounds};

use crate::contrast::{self, Kind, Options, Rect, Region};
use crate::frame::Frame;

/// The findings and what couldn't run, for `tree` as drawn in `frame`. `scale` is the pixels per
/// dp/pt; without it large text can't be told from small, so nothing is judged. `level` picks the
/// thresholds: AA's 1.4.3 or AAA's 1.4.6.
pub fn evaluate(tree: &A11yNode, frame: &Frame, scale: Option<f64>, level: Level) -> (Vec<Finding>, Vec<NotEvaluated>) {
    let rule = Rule::InsufficientContrast;
    let mut nodes = Vec::new();
    collect(tree, &mut nodes);
    let text: Vec<&&A11yNode> = nodes.iter().filter(|n| labeled(n) && !n.children.iter().any(has_label_below)).collect();
    let Some(scale) = scale.filter(|s| s.is_finite() && *s > 0.0) else {
        let reasons = if text.is_empty() {
            Vec::new()
        } else {
            vec![NotEvaluated { rule, reason: "the pixels per dp/pt are unknown, so text can't be told from large text".into() }]
        };
        return (Vec::new(), reasons);
    };
    let (mut out, mut boxless) = (Vec::new(), 0);
    for n in text {
        let Some(rect) = n.bounds.and_then(|b| clip(b, frame)) else {
            boxless += usize::from(n.bounds.is_none());
            continue;
        };
        let report = contrast::check(frame, &Options { region: Some(rect), scale });
        let worst = report.regions.iter().filter(|r| r.ratio < required(r, level)).min_by(|a, b| a.ratio.total_cmp(&b.ratio));
        if let Some(r) = worst {
            let mut f = finding(rule, n, message(r, level), None, Some(detail(r, level)));
            f.criterion = level.contrast_criterion();
            out.push(f);
        }
    }
    let not_evaluated =
        if boxless > 0 { vec![NotEvaluated { rule, reason: format!("{boxless} labeled element(s) have no bounds") }] } else { Vec::new() };
    (out, not_evaluated)
}

fn labeled(n: &A11yNode) -> bool {
    n.label.as_deref().is_some_and(|s| !s.trim().is_empty())
}

fn has_label_below(n: &A11yNode) -> bool {
    labeled(n) || n.children.iter().any(has_label_below)
}

/// The part of `b` on the frame, `None` when nothing of it is.
fn clip(b: Bounds, frame: &Frame) -> Option<Rect> {
    let (x0, y0) = (b.x.max(0), b.y.max(0));
    let x1 = i64::from(b.x) + i64::from(b.width);
    let y1 = i64::from(b.y) + i64::from(b.height);
    let (x1, y1) = (x1.min(i64::from(frame.width)), y1.min(i64::from(frame.height)));
    (i64::from(x0) < x1 && i64::from(y0) < y1).then(|| Rect {
        x: x0 as u32,
        y: y0 as u32,
        width: (x1 - i64::from(x0)) as u32,
        height: (y1 - i64::from(y0)) as u32,
    })
}

/// The least ratio for a region at `level`.
fn required(r: &Region, level: Level) -> f64 {
    match r.kind {
        Kind::Text => level.text_ratio(false),
        Kind::LargeText => level.text_ratio(true),
        Kind::Component => r.kind.required(),
    }
}

/// A ratio to 2 places, never rounded up across the line a finding is under (4.499 is not 4.50).
fn shown(r: &Region, level: Level) -> f64 {
    let need = required(r, level);
    let shown = (r.ratio * 100.0).round() / 100.0;
    if shown >= need { need - 0.01 } else { shown }
}

fn message(r: &Region, level: Level) -> String {
    format!("Contrast is {:.2}:1 (minimum: {}:1)", shown(r, level), required(r, level))
}

fn detail(r: &Region, level: Level) -> Contrast {
    Contrast {
        ratio: shown(r, level),
        required: required(r, level),
        foreground: contrast::hex(r.foreground),
        background: contrast::hex(r.background),
    }
}

#[cfg(test)]
#[path = "a11y_contrast_tests.rs"]
mod tests;
