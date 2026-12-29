//! Static accessibility lint for a spec: unlabeled controls, images and text fields, low text
//! contrast per color mode, small touch targets, empty headings and a node `transition` without
//! `visibleWhen`. It reads the spec only and never refuses one; findings are advisory. Ported from
//! AutoMobile's `prototypeAccessibilityLint.ts` and `prototypeContrast.ts`.
//!
//! Not ported yet: the two translation rules (`missing-translation`, `unknown-translation-key`,
//! which need plural categories) and component expansion. A spec that declares `components` is
//! answered with `unchecked: "components"` and no findings, never a partial lint.
//!
//! Nodes are visited in key-sorted order within a node (`serde_json` objects iterate sorted), where
//! AutoMobile visits authored order; a spec's findings are the same set either way.

pub mod contrast;

use contrast::{Mode, Palette, Rgba, composite, contrast_ratio, resolve_color, role_palette};
use serde::Serialize;
use serde_json::{Map, Value};

/// The most findings a result lists.
pub const MAX_FINDINGS: usize = 50;
/// Material's 48 dp touch target (44 pt on iOS).
pub const MIN_TOUCH_TARGET_DP: f64 = 48.0;
const NORMAL_TEXT_CONTRAST: f64 = 4.5;
const LARGE_TEXT_CONTRAST: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    EmptyHeading,
    UnlabeledControl,
    UnlabeledImage,
    UnlabeledTextField,
    LowContrast,
    SmallTouchTarget,
    TransitionWithoutVisibleWhen,
}

impl Rule {
    pub fn as_str(self) -> &'static str {
        match self {
            Rule::EmptyHeading => "empty-heading",
            Rule::UnlabeledControl => "unlabeled-control",
            Rule::UnlabeledImage => "unlabeled-image",
            Rule::UnlabeledTextField => "unlabeled-text-field",
            Rule::LowContrast => "low-contrast",
            Rule::SmallTouchTarget => "small-touch-target",
            Rule::TransitionWithoutVisibleWhen => "transition-without-visible-when",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub rule: Rule,
    /// The node's path in the spec, as validation errors spell it.
    pub path: String,
    pub detail: String,
    /// `low-contrast`: the color mode the ratio was computed in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// `low-contrast`: the ratio found; `small-touch-target`: the smallest authored side in dp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The minimum the value falls short of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
}

impl Finding {
    fn new(rule: Rule, path: &str, detail: String) -> Self {
        Finding { rule, path: path.to_string(), detail, mode: None, value: None, minimum: None }
    }
}

/// A lint result: the findings capped at [`MAX_FINDINGS`], how many there were before the cap, and
/// what was not checked.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Findings {
    pub findings: Vec<Finding>,
    pub total: usize,
    /// Set when part of the spec is beyond the lint (`"components"`): then there are no findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchecked: Option<&'static str>,
}

/// Fields that give a node an accessible name.
const NAME_FIELDS: [&str; 6] = ["label", "contentDescription", "text", "spans", "headline", "title"];
const TAP_FIELDS: [&str; 3] = ["onTap", "onLongPress", "onDoubleTap"];
/// Controls whose only name is an optional `label` or `contentDescription`.
const LABEL_OPTIONAL_CONTROLS: [&str; 6] = ["iconButton", "fab", "switch", "checkbox", "slider", "select"];
/// Nodes a user acts on even without `onTap`.
const CONTROL_TYPES: [&str; 12] = [
    "iconButton",
    "fab",
    "switch",
    "checkbox",
    "slider",
    "select",
    "button",
    "chip",
    "textField",
    "searchBar",
    "segmentedButton",
    "radioGroup",
];
/// Components that paint their own surface, so the background under their content is unknown.
const SURFACE_TYPES: [&str; 13] = [
    "card",
    "dialog",
    "popover",
    "bottomSheet",
    "tooltip",
    "drawer",
    "snackbar",
    "topAppBar",
    "bottomNav",
    "tabBar",
    "button",
    "fab",
    "chip",
];

/// What a node paints under its children, per mode; `None` when the host cannot know it.
type Backgrounds = [Option<Rgba>; 2];

struct Visit<'a> {
    node: &'a Map<String, Value>,
    path: String,
    backgrounds: Backgrounds,
}

struct Context {
    modes: Vec<Mode>,
    palettes: [Palette; 2],
}

impl Context {
    fn palette(&self, mode: Mode) -> &Palette {
        &self.palettes[mode as usize]
    }
}

/// Every finding for a validated spec, in tree order, and how many there were before the cap.
pub fn lint(spec: &Value) -> Findings {
    let declared = |components: &Value| !components.is_null() && components.as_object().is_none_or(|map| !map.is_empty());
    if spec.get("components").is_some_and(declared) {
        return Findings { unchecked: Some("components"), ..Findings::default() };
    }
    let context = lint_context(spec);
    let mut findings = Vec::new();
    let mut pending = Vec::new();
    if let Some(root) = spec.get("root").and_then(Value::as_object) {
        pending.push(Visit { node: root, path: "root".to_string(), backgrounds: root_backgrounds(&context) });
    }
    while let Some(visit) = pending.pop() {
        node_findings(&visit, &context, &mut findings);
        let backgrounds = child_backgrounds(&visit, &context);
        let children = node_children(visit.node);
        pending.extend(children.into_iter().rev().map(|(node, suffix)| Visit {
            node,
            path: format!("{}{suffix}", visit.path),
            backgrounds,
        }));
    }
    let total = findings.len();
    findings.truncate(MAX_FINDINGS);
    Findings { findings, total, unchecked: None }
}

fn lint_context(spec: &Value) -> Context {
    let mode = spec.get("theme").and_then(|theme| theme.get("mode")).and_then(Value::as_str);
    let modes = match mode {
        Some("light") => vec![Mode::Light],
        Some("dark") => vec![Mode::Dark],
        _ => Mode::ALL.to_vec(),
    };
    Context { modes, palettes: [role_palette(spec, Mode::Light), role_palette(spec, Mode::Dark)] }
}

fn root_backgrounds(context: &Context) -> Backgrounds {
    let mut backgrounds = [None, None];
    for &mode in &context.modes {
        backgrounds[mode as usize] = context.palette(mode).get("surface").copied();
    }
    backgrounds
}

/// Node containers; opaque payloads are never children.
fn node_children(node: &Map<String, Value>) -> Vec<(&Map<String, Value>, String)> {
    let adaptive = node.get("type").and_then(Value::as_str) == Some("adaptive");
    let list = node.get("type").and_then(Value::as_str) == Some("list");
    let mut children = Vec::new();
    for (key, value) in node {
        let single = key == "child"
            || (adaptive && ["list", "detail", "content", "main", "supporting"].contains(&key.as_str()))
            || (list && ["header", "footer"].contains(&key.as_str()));
        if single && let Some(child) = value.as_object() {
            children.push((child, format!(".{key}")));
        }
        if key == "children"
            && let Some(items) = value.as_array()
        {
            children.extend(items.iter().enumerate().filter_map(|(index, item)| Some((item.as_object()?, format!(".children[{index}]")))));
        }
        if key == "screens"
            && let Some(screens) = value.as_object()
        {
            children.extend(screens.iter().filter_map(|(name, screen)| {
                Some((screen.as_object()?, format!(".screens[{}]", crate::json::stringify(&Value::String(name.clone())))))
            }));
        }
    }
    children
}

fn node_findings(visit: &Visit, context: &Context, out: &mut Vec<Finding>) {
    let (node, path) = (visit.node, visit.path.as_str());
    label_findings(node, path, out);
    let heading = node.get("semantics").and_then(|semantics| semantics.get("heading")) == Some(&Value::Bool(true));
    if heading && !has_name(node) {
        out.push(Finding::new(
            Rule::EmptyHeading,
            &format!("{path}.semantics.heading"),
            "Heading has no text or accessible label.".to_string(),
        ));
    }
    touch_target_findings(node, path, out);
    contrast_findings(visit, context, out);
    transition_findings(node, path, out);
}

fn type_of(node: &Map<String, Value>) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or("undefined")
}

/// A node `transition` only animates the `visibleWhen` enter and exit, so one without `visibleWhen`
/// never runs. A stack's `transition` animates screen navigation instead.
fn transition_findings(node: &Map<String, Value>, path: &str, out: &mut Vec<Finding>) {
    if !node.contains_key("transition") || type_of(node) == "stack" || node.contains_key("visibleWhen") {
        return;
    }
    out.push(Finding::new(
        Rule::TransitionWithoutVisibleWhen,
        path,
        format!(
            "This {} has a transition but no visibleWhen, so nothing ever enters or exits and the transition has no effect. Add visibleWhen, or remove the transition.",
            type_of(node)
        ),
    ));
}

fn is_tappable(node: &Map<String, Value>) -> bool {
    TAP_FIELDS.iter().any(|field| node.contains_key(*field))
}

/// JavaScript's `trim()` leaves nothing: whitespace as `String.prototype.trim` counts it.
fn blank(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() && c != '\u{85}' || c == '\u{feff}')
}

/// A name value: a non-blank string, or spans one of which has text.
fn names(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(text)) => !blank(text),
        Some(Value::Array(spans)) => spans.iter().any(|span| match span.get("text") {
            None | Some(Value::Null) => false,
            Some(Value::String(text)) => !blank(text),
            Some(_) => true,
        }),
        _ => false,
    }
}

fn has_own_name(node: &Map<String, Value>) -> bool {
    names(node.get("semantics").and_then(|semantics| semantics.get("label"))) || NAME_FIELDS.iter().any(|field| names(node.get(*field)))
}

/// A tappable container is named by any text, label or description inside it (merged semantics).
fn has_name(node: &Map<String, Value>) -> bool {
    let mut pending = vec![node];
    while let Some(current) = pending.pop() {
        if has_own_name(current) {
            return true;
        }
        pending.extend(node_children(current).into_iter().map(|(child, _)| child));
    }
    false
}

fn label_findings(node: &Map<String, Value>, path: &str, out: &mut Vec<Finding>) {
    let kind = type_of(node);
    if kind == "textField" || kind == "searchBar" {
        let text = |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|text| !blank(text));
        let named = text(node.get("semantics").and_then(|semantics| semantics.get("label")))
            || ["label", "placeholder", "contentDescription"].iter().any(|field| text(node.get(*field)));
        if !named {
            out.push(Finding::new(
                Rule::UnlabeledTextField,
                path,
                format!(
                    "This {kind} has no label, placeholder or contentDescription, so a screen reader cannot say what to type. Add a label."
                ),
            ));
        }
    } else if LABEL_OPTIONAL_CONTROLS.contains(&kind) || is_tappable(node) {
        if !has_name(node) {
            out.push(Finding::new(
                Rule::UnlabeledControl,
                path,
                format!("This {kind} can be activated but has no label, text or contentDescription, so a screen reader announces it without a name. Add contentDescription (or label)."),
            ));
        }
    } else if (kind == "image" || kind == "icon") && node.contains_key("testTag") && !has_own_name(node) {
        out.push(Finding::new(
            Rule::UnlabeledImage,
            path,
            format!("This {kind} has a testTag, so it is exposed to accessibility, but has no contentDescription. Add one, or drop the testTag to leave it decorative (an untagged, non-tappable {kind} without a description is hidden from screen readers)."),
        ));
    }
}

fn authored_dp(style: Option<&Map<String, Value>>, field: &str) -> Option<f64> {
    let value = style?.get(field)?;
    value.as_f64().or_else(|| value.get("dp")?.as_f64())
}

fn touch_target_findings(node: &Map<String, Value>, path: &str, out: &mut Vec<Finding>) {
    if !is_tappable(node) && !CONTROL_TYPES.contains(&type_of(node)) {
        return;
    }
    let style = node.get("style").and_then(Value::as_object);
    let smallest = ["width", "height", "maxWidth", "maxHeight"].iter().filter_map(|field| authored_dp(style, field)).reduce(f64::min);
    let Some(smallest) = smallest.filter(|smallest| *smallest < MIN_TOUCH_TARGET_DP) else {
        return;
    };
    out.push(Finding {
        value: Some(smallest),
        minimum: Some(MIN_TOUCH_TARGET_DP),
        ..Finding::new(
            Rule::SmallTouchTarget,
            path,
            format!(
                "This {} is authored {smallest}dp on one side, below the {MIN_TOUCH_TARGET_DP}dp touch target (44pt on iOS). Make it at least {MIN_TOUCH_TARGET_DP}dp, or pad it.",
                type_of(node)
            ),
        )
    });
}

/// What a node paints under its children, per mode.
fn child_backgrounds(visit: &Visit, context: &Context) -> Backgrounds {
    let style = visit.node.get("style").and_then(Value::as_object);
    let field = |name: &str| style.and_then(|style| style.get(name));
    if field("gradient").is_some() || field("alpha").is_some() {
        return [None, None];
    }
    let Some(background) = field("background") else {
        return if SURFACE_TYPES.contains(&type_of(visit.node)) { [None, None] } else { visit.backgrounds };
    };
    let mut backgrounds = [None, None];
    for &mode in &context.modes {
        let Some(painted) = resolve_color(background, mode, context.palette(mode)) else { continue };
        let under = visit.backgrounds[mode as usize];
        if painted.a < 1.0 {
            backgrounds[mode as usize] = under.map(|under| composite(painted, under));
        } else {
            backgrounds[mode as usize] = Some(painted);
        }
    }
    backgrounds
}

fn is_large_text(style: &Map<String, Value>) -> bool {
    let size = style.get("textSize").and_then(Value::as_f64).unwrap_or(0.0);
    let bold = style.get("fontWeight").and_then(Value::as_f64).is_some_and(|weight| weight >= 700.0);
    let role = style.get("textStyle").and_then(Value::as_str).unwrap_or("");
    size >= 24.0 || (bold && size >= 18.66) || role.starts_with("display") || role.starts_with("headline")
}

/// Text with an authored color, against the nearest background the host can resolve.
fn contrast_findings(visit: &Visit, context: &Context, out: &mut Vec<Finding>) {
    let Some(style) = visit.node.get("style").and_then(Value::as_object) else { return };
    if type_of(visit.node) != "text" || !style.contains_key("color") || style.contains_key("alpha") {
        return;
    }
    let minimum = if is_large_text(style) { LARGE_TEXT_CONTRAST } else { NORMAL_TEXT_CONTRAST };
    let backgrounds = child_backgrounds(visit, context);
    for &mode in &context.modes {
        let Some(background) = backgrounds[mode as usize] else { continue };
        let Some(color) = resolve_color(&style["color"], mode, context.palette(mode)) else { continue };
        let color = if color.a < 1.0 { composite(color, background) } else { color };
        let ratio = contrast_ratio(color, background);
        if ratio >= minimum {
            continue;
        }
        out.push(Finding {
            mode: Some(mode),
            value: Some((ratio * 100.0 + 0.5).floor() / 100.0),
            minimum: Some(minimum),
            ..Finding::new(
                Rule::LowContrast,
                &visit.path,
                format!(
                    "Text color against its background is {ratio:.2}:1 in {} mode; WCAG AA needs {minimum}:1 for {} text.",
                    mode.as_str(),
                    if minimum == LARGE_TEXT_CONTRAST { "large" } else { "normal" }
                ),
            )
        });
    }
}
