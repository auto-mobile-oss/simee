//! The tree-only WCAG rules of AutoMobile's accessibility audit (#3539, part of #672), over the
//! shared [`A11yNode`] tree: `missing-content-description` (1.1.1), `touch-target-too-small`
//! (2.5.5, 44 x 44 dp/pt) and `unlabeled-form-input` (3.3.2). Contrast needs pixels and lives in
//! `sim-core`'s `contrast`.
//!
//! The conditions are ported from AutoMobile's `src/features/accessibility/WcagAudit.ts`
//! (`checkMissingContentDescriptions` `:298-307`, `checkTouchTargetSizes` `:415-452`,
//! `checkFormInputLabels` and `LABEL_GAP_DP` `:497-521`, `generateFingerprint` `:589-598`,
//! `MAX_ACCESSIBILITY_VIOLATIONS` `:93` and `capAccessibilityViolations` `:106`) and
//! `AuditElementProjection.ts` (a clickable container named by its descendants).
//!
//! Bounds are screen pixels on both platforms, so a size in dp/pt needs the pixels per unit:
//! Android's `density / 160`, iOS's screen scale. The caller passes it, and when it is `None` the
//! rules that need it say so in [`Report::not_evaluated`]; nothing is evaluated against a guess.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{A11yNode, Bounds, Role};

/// The most findings a report lists (AutoMobile's `MAX_ACCESSIBILITY_VIOLATIONS`).
pub const MAX_FINDINGS: usize = 50;
/// The smallest touch target, in dp (Android) or pt (iOS), on each side.
pub const MIN_TARGET: f64 = 44.0;
/// How far a label may sit from its input, in dp/pt (`LABEL_GAP_DP`).
pub const LABEL_GAP: f64 = 50.0;

/// The WCAG conformance level the contrast thresholds come from (`level`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    /// 1.4.3: 4.5:1 for text, 3:1 for large text and components.
    #[default]
    Aa,
    /// 1.4.6: 7:1 for text, 4.5:1 for large text. Components stay at 3:1 (1.4.11 has no AAA).
    Aaa,
}

impl Level {
    pub fn parse(s: &str) -> Result<Level, String> {
        match s {
            "aa" => Ok(Level::Aa),
            "aaa" => Ok(Level::Aaa),
            other => Err(format!("unknown level `{other}` (aa or aaa)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Aa => "aa",
            Level::Aaa => "aaa",
        }
    }

    /// The criterion contrast findings cite at this level.
    pub fn contrast_criterion(self) -> &'static str {
        match self {
            Level::Aa => "1.4.3",
            Level::Aaa => "1.4.6",
        }
    }

    /// The least ratio for text (`large` is 18 pt and over).
    pub fn text_ratio(self, large: bool) -> f64 {
        match (self, large) {
            (Level::Aa, false) => 4.5,
            (Level::Aaa, false) => 7.0,
            (Level::Aa, true) => 3.0,
            (Level::Aaa, true) => 4.5,
        }
    }
}

/// Keeps the findings whose element's box shares area with `region` (screen pixels, as the tree's
/// bounds): an element partly inside counts whole, one with no box or none inside doesn't.
pub fn retain_in_region(findings: &mut Vec<Finding>, root: &A11yNode, region: &Bounds) {
    let inside: BTreeSet<String> = nodes_in_region(root, region).into_iter().collect();
    findings.retain(|f| inside.contains(&f.node));
}

/// The ids of the elements whose box shares area with `region`.
pub fn nodes_in_region(root: &A11yNode, region: &Bounds) -> Vec<String> {
    let mut nodes = Vec::new();
    collect(root, &mut nodes);
    nodes.iter().filter(|n| n.bounds.is_some_and(|b| b.intersects(region))).map(|n| n.id.clone()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Rule {
    #[serde(rename = "missing-content-description")]
    MissingContentDescription,
    #[serde(rename = "touch-target-too-small")]
    TouchTargetTooSmall,
    #[serde(rename = "unlabeled-form-input")]
    UnlabeledFormInput,
    /// 1.4.3, judged from pixels inside an element's bounds: `sim_core::a11y_contrast` makes these.
    #[serde(rename = "insufficient-contrast")]
    InsufficientContrast,
    /// 2.4.6: different controls on one screen with the same label.
    #[serde(rename = "duplicate-label")]
    DuplicateLabel,
    /// 1.3.1, 2.4.6: several sections and no heading.
    #[serde(rename = "missing-heading")]
    MissingHeading,
    /// 2.4.3: reading order that jumps back up the screen.
    #[serde(rename = "focus-order")]
    FocusOrder,
}

impl Rule {
    pub const ALL: [Rule; 7] = [
        Rule::MissingContentDescription,
        Rule::TouchTargetTooSmall,
        Rule::UnlabeledFormInput,
        Rule::InsufficientContrast,
        Rule::DuplicateLabel,
        Rule::MissingHeading,
        Rule::FocusOrder,
    ];

    /// A rule by its name (`missing-content-description`, ...).
    pub fn parse(name: &str) -> Option<Rule> {
        Rule::ALL.into_iter().find(|r| r.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Rule::MissingContentDescription => "missing-content-description",
            Rule::TouchTargetTooSmall => "touch-target-too-small",
            Rule::UnlabeledFormInput => "unlabeled-form-input",
            Rule::InsufficientContrast => "insufficient-contrast",
            Rule::DuplicateLabel => "duplicate-label",
            Rule::MissingHeading => "missing-heading",
            Rule::FocusOrder => "focus-order",
        }
    }

    /// The WCAG success criterion; a rule that serves two names both, as a comma list (`1.3.1, 2.4.6`).
    pub fn criterion(self) -> &'static str {
        match self {
            Rule::MissingContentDescription => "1.1.1",
            Rule::TouchTargetTooSmall => "2.5.5",
            Rule::UnlabeledFormInput => "3.3.2",
            Rule::InsufficientContrast => "1.4.3",
            Rule::DuplicateLabel => "2.4.6",
            Rule::MissingHeading => "1.3.1, 2.4.6",
            Rule::FocusOrder => "2.4.3",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Rule::TouchTargetTooSmall | Rule::DuplicateLabel | Rule::FocusOrder => Severity::Warning,
            Rule::MissingHeading => Severity::Info,
            _ => Severity::Error,
        }
    }
}

/// Most severe first when ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub rule: Rule,
    pub severity: Severity,
    pub criterion: &'static str,
    /// The element's [`A11yNode::id`].
    pub node: String,
    pub message: String,
    /// The measured size in whole dp/pt, rounded down (touch targets only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    /// The measured colors and ratio (contrast only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast: Option<Contrast>,
    /// Stable across reads of the same tree: a hash of the rule and the element's identity.
    pub fingerprint: String,
}

/// How an element's text measured against the background behind it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Contrast {
    pub ratio: f64,
    pub required: f64,
    /// `#rrggbb`.
    pub foreground: String,
    pub background: String,
}

/// A rule (or part of one) the audit could not run, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NotEvaluated {
    pub rule: Rule,
    pub reason: String,
}

/// What a cap left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Truncated {
    pub total: usize,
    pub omitted: usize,
    pub omitted_by_rule: BTreeMap<Rule, usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    /// At most [`MAX_FINDINGS`], errors before warnings, detection order within each.
    pub findings: Vec<Finding>,
    /// Findings per rule before the cap, with a 0 for each rule that found nothing. Every rule is
    /// listed; a caller that ran fewer filters it.
    pub summary: BTreeMap<Rule, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncated>,
    pub not_evaluated: Vec<NotEvaluated>,
}

/// Pixels per dp for an Android density in dpi (`wm density`); `None` for 0 (a failed lookup).
pub fn android_scale(density_dpi: u32) -> Option<f64> {
    (density_dpi > 0).then(|| f64::from(density_dpi) / 160.0)
}

/// Runs the tree rules over a tree (contrast needs pixels: `sim_core::a11y_contrast`). `px_per_unit` is the pixels per dp/pt, `None` when unknown.
pub fn audit(root: &A11yNode, px_per_unit: Option<f64>) -> Report {
    let (findings, not_evaluated) = evaluate(root, px_per_unit);
    cap(findings, not_evaluated)
}

/// The tree rules' findings before the cap and what they couldn't evaluate: what a baseline records.
pub fn evaluate(root: &A11yNode, px_per_unit: Option<f64>) -> (Vec<Finding>, Vec<NotEvaluated>) {
    let scale = px_per_unit.filter(|s| s.is_finite() && *s > 0.0);
    let mut nodes = Vec::new();
    collect(root, &mut nodes);
    let mut findings = missing_descriptions(&nodes);
    let mut not_evaluated = Vec::new();
    findings.extend(touch_targets(&nodes, scale, &mut not_evaluated));
    findings.extend(unlabeled_inputs(&nodes, scale, &mut not_evaluated));
    findings.extend(duplicate_labels(&nodes));
    findings.extend(missing_heading(root, &nodes, &mut not_evaluated));
    findings.extend(focus_order(root, &nodes));
    (findings, not_evaluated)
}

/// Orders by severity (stable) and applies [`MAX_FINDINGS`].
pub fn cap(mut findings: Vec<Finding>, not_evaluated: Vec<NotEvaluated>) -> Report {
    let mut summary: BTreeMap<Rule, usize> = Rule::ALL.iter().map(|r| (*r, 0)).collect();
    for f in &findings {
        *summary.entry(f.rule).or_default() += 1;
    }
    findings.sort_by_key(|f| f.severity);
    let total = findings.len();
    let truncated = (total > MAX_FINDINGS).then(|| {
        let mut omitted_by_rule = BTreeMap::new();
        for f in &findings[MAX_FINDINGS..] {
            *omitted_by_rule.entry(f.rule).or_default() += 1;
        }
        Truncated { total, omitted: total - MAX_FINDINGS, omitted_by_rule }
    });
    findings.truncate(MAX_FINDINGS);
    Report { findings, summary, truncated, not_evaluated }
}

/// Every node on screen, parents before children: a node scrolled out of sight (`visible: false`,
/// [`crate::mark_clipped`]) isn't judged (#4190), though what it holds still is.
pub fn collect<'a>(n: &'a A11yNode, out: &mut Vec<&'a A11yNode>) {
    if n.visible {
        out.push(n);
    }
    for c in &n.children {
        collect(c, out);
    }
}

fn class(n: &A11yNode) -> Option<&str> {
    n.native.get("class").and_then(|v| v.as_str())
}

fn clickable(n: &A11yNode) -> bool {
    n.actions.iter().any(|a| a == "click" || a == "press")
}

/// The element names itself. An Android field's `text` is what was typed, which AutoMobile counts
/// as a label; an iOS field's value is not one.
fn has_own_name(n: &A11yNode) -> bool {
    n.label.as_deref().is_some_and(|s| !s.is_empty()) || (class(n).is_some() && n.value.as_deref().is_some_and(|s| !s.is_empty()))
}

/// `missing-content-description`: a clickable, focusable or checkable element with no name, unless
/// descendants name it (a clickable container is announced by their merged text).
fn missing_descriptions(nodes: &[&A11yNode]) -> Vec<Finding> {
    nodes
        .iter()
        .filter(|n| {
            let interactive = clickable(n) || n.focusable == Some(true) || n.checked.is_some();
            interactive && !has_own_name(n) && !(clickable(n) && (descendant_named(n) || only_a_number(n)))
        })
        .map(|n| {
            let kind = class(n).map_or_else(|| n.role.as_str().to_string(), str::to_string);
            finding(Rule::MissingContentDescription, n, format!("Interactive element ({kind}) lacks an accessible label"), None, None)
        })
        .collect()
}

/// A descendant's label says something: a lone glyph ("•") doesn't name a control, any letter does.
fn descendant_named(n: &A11yNode) -> bool {
    n.children.iter().any(|c| c.label.as_deref().is_some_and(|s| s.chars().any(char::is_alphabetic)) || descendant_named(c))
}

/// A number is all the control holds: the key of a PIN pad. Beside an icon or another text it is a
/// badge, which doesn't name the control (#5139, AutoMobile's `isSingleTextControl`).
fn only_a_number(n: &A11yNode) -> bool {
    fn walk<'a>(n: &'a A11yNode, texts: &mut Vec<&'a str>) -> bool {
        n.children.iter().all(|c| {
            let picture = c.role == Role::Image || class(c).is_some_and(|k| k.contains("Image") || k.contains("Icon"));
            let said = [c.label.as_deref(), c.value.as_deref()].into_iter().flatten().map(str::trim).find(|s| !s.is_empty());
            texts.extend(said);
            !picture && walk(c, texts)
        })
    }
    let mut texts = Vec::new();
    walk(n, &mut texts) && matches!(texts[..], [one] if one.chars().any(char::is_numeric))
}

/// `touch-target-too-small`: a clickable element under 44 dp/pt on either side.
fn touch_targets(nodes: &[&A11yNode], scale: Option<f64>, not_evaluated: &mut Vec<NotEvaluated>) -> Vec<Finding> {
    let rule = Rule::TouchTargetTooSmall;
    let clickables: Vec<&&A11yNode> = nodes.iter().filter(|n| clickable(n)).collect();
    let Some(scale) = scale else {
        if !clickables.is_empty() {
            not_evaluated
                .push(NotEvaluated { rule, reason: "the pixels per dp/pt are unknown, and a size isn't judged against a guess".into() });
        }
        return Vec::new();
    };
    let min_px = MIN_TARGET * scale;
    let mut out = Vec::new();
    let mut boxless = 0;
    for n in clickables {
        let Some(b) = n.bounds else {
            boxless += 1;
            continue;
        };
        if f64::from(b.width) < min_px || f64::from(b.height) < min_px {
            let (w, h) = ((f64::from(b.width) / scale).floor() as u32, (f64::from(b.height) / scale).floor() as u32);
            let message = format!("Touch target is too small: {w}x{h} (minimum: 44x44)");
            out.push(finding(rule, n, message, Some((w, h)), None));
        }
    }
    if boxless > 0 {
        not_evaluated.push(NotEvaluated { rule, reason: format!("{boxless} clickable element(s) have no bounds") });
    }
    out
}

fn is_input(n: &A11yNode) -> bool {
    match class(n) {
        Some(c) => ["EditText", "Spinner", "CheckBox", "RadioButton"].iter().any(|k| c.contains(k)),
        None => matches!(n.role, Role::TextField | Role::Checkbox | Role::Radio),
    }
}

/// Text that can label an input: a `TextView` (or a classless text node, as Compose and iOS draw
/// them) with text.
fn is_label_text(n: &A11yNode) -> bool {
    let kind = match class(n) {
        Some(c) => c.contains("TextView"),
        None => matches!(n.role, Role::Text | Role::Heading),
    };
    kind && n.label.as_deref().is_some_and(|s| !s.is_empty()) && n.bounds.is_some()
}

/// `unlabeled-form-input`: an input with no name of its own and no label text within 50 dp/pt.
fn unlabeled_inputs(nodes: &[&A11yNode], scale: Option<f64>, not_evaluated: &mut Vec<NotEvaluated>) -> Vec<Finding> {
    let rule = Rule::UnlabeledFormInput;
    let nameless: Vec<&&A11yNode> = nodes.iter().filter(|n| is_input(n) && !has_own_name(n)).collect();
    if nameless.is_empty() {
        return Vec::new();
    }
    let Some(scale) = scale else {
        let reason = format!(
            "the pixels per dp/pt are unknown, so {} input(s) without a label of their own can't be checked for a nearby one",
            nameless.len()
        );
        not_evaluated.push(NotEvaluated { rule, reason });
        return Vec::new();
    };
    let gate = LABEL_GAP * scale;
    let labels: Vec<Bounds> = nodes.iter().filter(|n| is_label_text(n)).filter_map(|n| n.bounds).collect();
    let mut out = Vec::new();
    let mut boxless = 0;
    for n in nameless {
        let Some(b) = n.bounds else {
            boxless += 1;
            continue;
        };
        let nearest = labels.iter().map(|l| gap(&b, l)).fold(f64::INFINITY, f64::min);
        if nearest > gate {
            let kind = class(n).map_or_else(|| n.role.as_str().to_string(), str::to_string);
            out.push(finding(rule, n, format!("Form input ({kind}) lacks an accessible label"), None, None));
        }
    }
    if boxless > 0 {
        not_evaluated.push(NotEvaluated { rule, reason: format!("{boxless} input(s) have no bounds to measure a label's distance from") });
    }
    out
}

/// The distance between the nearest edges of two boxes; 0 when they overlap or touch.
fn gap(a: &Bounds, b: &Bounds) -> f64 {
    let dx = 0.max(a.x - (b.x + b.width)).max(b.x - (a.x + a.width));
    let dy = 0.max(a.y - (b.y + b.height)).max(b.y - (a.y + a.height));
    f64::from(dx).hypot(f64::from(dy))
}

fn normalized_label(n: &A11yNode) -> Option<String> {
    let l = n.label.as_deref()?.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    (!l.is_empty()).then_some(l)
}

/// Whether `a` is `b` or one inside the other: a clickable row and the clickable text it holds
/// are one action, not two.
fn nested(a: &A11yNode, b: &A11yNode) -> bool {
    let (x, y) = (a.id.as_str(), b.id.as_str());
    let inside = |outer: &str, inner: &str| inner.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
    inside(x, y) || inside(y, x)
}

/// The same control listed twice: the iOS reader gives a cell under two parents, with one `ax_id`
/// and one box.
fn same_control(a: &A11yNode, b: &A11yNode) -> bool {
    let ax = |n: &A11yNode| n.native.get("ax_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
    a.bounds.is_some() && a.bounds == b.bounds && a.label == b.label || ax(a).is_some() && ax(a) == ax(b)
}

/// `duplicate-label`: a clickable element whose label an earlier clickable element (in reading
/// order) already has, unless one holds the other. A screen reader user hears two controls with the
/// same name and can't tell them apart; the tree doesn't say what each does, so this is a warning.
fn duplicate_labels(nodes: &[&A11yNode]) -> Vec<Finding> {
    let ids = clickable_ids(nodes);
    let mut seen: BTreeMap<String, Vec<&A11yNode>> = BTreeMap::new();
    let mut out = Vec::new();
    for n in nodes.iter().copied().filter(|n| clickable(n) && n.role != Role::Slider && !not_a_stop(n, &ids)) {
        let Some(label) = normalized_label(n) else { continue };
        let group = seen.entry(label).or_default();
        if let Some(first) = group.first().filter(|_| !group.iter().any(|g| nested(g, n) || same_control(g, n))) {
            let message =
                format!("Another control ({}) has the same label \"{}\"", first.id, n.label.as_deref().unwrap_or_default().trim());
            out.push(finding(Rule::DuplicateLabel, n, message, None, None));
        }
        group.push(n);
    }
    out
}

/// Something a user reads or operates: a label or an action, with a box.
fn is_content(n: &A11yNode) -> bool {
    n.bounds.is_some() && (clickable(n) || n.label.as_deref().is_some_and(|s| !s.trim().is_empty()))
}

fn content_leaves(n: &A11yNode) -> usize {
    let below: usize = n.children.iter().map(content_leaves).sum();
    if below == 0 && is_content(n) { 1 } else { below }
}

/// The sections under `n`: the innermost groups or lists with two or more content elements.
fn sections(n: &A11yNode) -> usize {
    let inner: usize = n.children.iter().map(sections).sum();
    if inner == 0 && matches!(n.role, Role::Group | Role::List) && content_leaves(n) >= 2 { 1 } else { inner }
}

/// Sections a screen needs before it should have a heading.
pub const HEADING_SECTIONS: usize = 3;

/// `missing-heading`: three or more sections and no heading anywhere. uiautomator's dump has no
/// heading flag, so a tree where no node says either way is `not_evaluated`, not headingless.
fn missing_heading(root: &A11yNode, nodes: &[&A11yNode], not_evaluated: &mut Vec<NotEvaluated>) -> Vec<Finding> {
    let rule = Rule::MissingHeading;
    let sections = sections(root);
    if sections < HEADING_SECTIONS {
        return Vec::new();
    }
    if nodes.iter().any(|n| n.heading == Some(true) || n.role == Role::Heading) {
        return Vec::new();
    }
    if nodes.iter().all(|n| n.heading.is_none()) {
        not_evaluated.push(NotEvaluated { rule, reason: "the platform doesn't report which elements are headings".into() });
        return Vec::new();
    }
    vec![finding(rule, root, format!("The screen has {sections} sections and no heading"), None, None)]
}

/// Not a stop of its own for a screen reader: the user can't interact with it (iOS's
/// `user_interaction_enabled`), or it isn't clickable itself and a clickable ancestor holds it,
/// which is read as one element. A clickable element inside a clickable one is still a stop.
fn not_a_stop(n: &A11yNode, clickable_ids: &BTreeSet<&str>) -> bool {
    n.native.get("user_interaction_enabled").and_then(|v| v.as_bool()) == Some(false)
        || (!clickable(n) && n.id.match_indices('.').any(|(i, _)| clickable_ids.contains(&n.id[..i])))
}

/// The ids of the clickable elements: ids are paths, so an ancestor's id is a prefix up to a dot.
fn clickable_ids<'a>(nodes: &[&'a A11yNode]) -> BTreeSet<&'a str> {
    nodes.iter().filter(|n| clickable(n)).map(|n| n.id.as_str()).collect()
}

/// The ids of headings drawn over a scroller: a non-clickable heading that is a sibling of a
/// scrolling container, inside its box, at any depth (a pinned section header). A clickable
/// sibling (a Back button, a toolbar) is still a stop, and so is any other text. A header is read where the reader lists it, not where
/// it sits, so it isn't compared against the stops around it.
fn pinned<'a>(n: &'a A11yNode, out: &mut BTreeSet<&'a str>) {
    for scroller in n.children.iter().filter(|c| c.role == Role::ScrollView) {
        let Some(area) = scroller.bounds else { continue };
        for sibling in n.children.iter().filter(|c| c.role != Role::ScrollView) {
            overlay_inside(sibling, &area, out);
        }
    }
    for c in &n.children {
        pinned(c, out);
    }
}

fn overlay_inside<'a>(n: &'a A11yNode, area: &Bounds, out: &mut BTreeSet<&'a str>) {
    let header = !clickable(n) && (n.role == Role::Heading || n.heading == Some(true));
    if header
        && n.bounds.is_some_and(|b| {
            b.x >= area.x && b.y >= area.y && b.x + b.width <= area.x + area.width && b.y + b.height <= area.y + area.height
        })
    {
        out.insert(n.id.as_str());
    }
    for c in &n.children {
        overlay_inside(c, area, out);
    }
}

/// A clickable element with a clickable one inside it: the inner ones are the stops.
fn holds_clickable(n: &A11yNode) -> bool {
    n.children.iter().any(|c| clickable(c) || holds_clickable(c))
}

/// A scroll bar (a slider the system adds, read wherever the platform puts it) or a labeled
/// container (a toolbar spanning the screen) isn't a stop in the reading order.
fn skipped_for_order(n: &A11yNode) -> bool {
    n.role == Role::Slider
        || (matches!(n.role, Role::Group | Role::Application | Role::ScrollView | Role::List | Role::Web) && !clickable(n))
}

/// `focus-order`: a content element with no content element inside it whose box sits above the
/// previous one in reading order by more than a row. Moving sideways or down is how reading
/// goes in either direction of writing; jumping back up is what a screen reader user can't predict.
fn focus_order(root: &A11yNode, nodes: &[&A11yNode]) -> Vec<Finding> {
    let ids = clickable_ids(nodes);
    let mut overlays = BTreeSet::new();
    pinned(root, &mut overlays);
    let mut leaves: Vec<&A11yNode> = Vec::new();
    for n in nodes.iter().copied().filter(|n| {
        is_content(n)
            && !skipped_for_order(n)
            && !overlays.contains(n.id.as_str())
            && !not_a_stop(n, &ids)
            && (if clickable(n) { !holds_clickable(n) } else { n.children.iter().all(|c| content_leaves(c) == 0) })
    }) {
        // The iOS reader lists a cell under two parents: its second copy isn't another stop.
        if !leaves.iter().any(|l| same_control(l, n)) {
            leaves.push(n);
        }
    }
    let mut out = Vec::new();
    for pair in leaves.windows(2) {
        let (Some(prev), Some(next)) = (pair[0].bounds, pair[1].bounds) else { continue };
        let row = f64::from(prev.height.min(next.height)) / 2.0;
        let (prev_mid, next_mid) = (f64::from(prev.y) + f64::from(prev.height) / 2.0, f64::from(next.y) + f64::from(next.height) / 2.0);
        if prev_mid - next_mid > row.max(1.0) {
            let message = format!("Reading order jumps up the screen from {} to this element", pair[0].id);
            out.push(finding(Rule::FocusOrder, pair[1], message, None, None));
        }
    }
    out
}

/// A finding on `n`.
pub fn finding(rule: Rule, n: &A11yNode, message: String, size: Option<(u32, u32)>, contrast: Option<Contrast>) -> Finding {
    Finding {
        rule,
        severity: rule.severity(),
        criterion: rule.criterion(),
        node: n.id.clone(),
        message,
        size,
        contrast,
        fingerprint: fingerprint(rule, n),
    }
}

/// SHA-256 of the rule and the element's identity (its identifier, class or role, box in pixels
/// and label), the first 128 bits in hex. The same fields AutoMobile hashes with MD5, so a
/// baseline survives a re-read but not a layout change. Baselines compare simee's own values.
pub fn fingerprint(rule: Rule, n: &A11yNode) -> String {
    let b = n.bounds.unwrap_or_default();
    let kind = class(n).unwrap_or_else(|| n.role.as_str());
    let data = format!(
        "{}\n{}\n{kind}\n{},{},{},{}\n{}",
        rule.as_str(),
        n.identifier.as_deref().unwrap_or_default(),
        b.x,
        b.y,
        b.width,
        b.height,
        n.label.as_deref().unwrap_or_default()
    );
    let mut hex = String::with_capacity(32);
    for byte in &Sha256::digest(data.as_bytes())[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
