//! The Compose export: a prototype spec rendered to Jetpack Compose (Material 3) Kotlin source.
//!
//! Pure and host-only: the spec value in, one `.kt` file's text out. The renderer covers the
//! layout and text nodes (`column`, `row`, `box`, `card`, `list`, `scroll`, `text`, `button`,
//! `textField`, `checkbox`, `switch`, `divider`, `spacer`, `icon`, `image`), the style fields
//! that map one to one (size, padding, background, corner radius, alpha, weight, text style,
//! color, font weight, spacing) and the `setState`, `increment` and `toggle` actions on state
//! keys. Everything else (a node type or field with no Compose counterpart here) is left out of
//! the source and named in [`ComposeExport::warnings`], so the caller can say what the file
//! does not carry.
//!
//! Nothing from the spec reaches the source unescaped: strings become Kotlin string literals
//! (`\`, `"`, `$` and control characters escaped), state keys become identifiers made only of
//! ASCII letters, digits and `_` (`s_` prefix, collisions numbered), colors are re-emitted from
//! parsed hex digits, numbers from parsed values, and enum-like names (text styles, color roles)
//! are looked up in a fixed table. The package name and function name are validated or derived,
//! never copied.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Map, Value};

/// Deepest node nesting rendered; a deeper node is left out with a warning. The contract's own
/// limit is far lower, this only bounds a caller that skipped validation.
const MAX_DEPTH: usize = 64;

/// What the export is asked to produce.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposeOptions {
    /// The Kotlin package; `prototype` when `None`. Dotted lowercase segments.
    pub package: Option<String>,
}

/// A rendered Compose file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposeExport {
    pub package: String,
    /// The composable's name, derived from the spec id (`Screen` suffix).
    pub function_name: String,
    /// The Kotlin source of the whole file.
    pub source: String,
    /// What the file leaves out: one line per skipped node type or field, in first-seen order.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ComposeExportError {
    #[error("the spec has no root node")]
    NoRoot,
    #[error("invalid package name {0:?}: use lowercase dotted segments that are not Kotlin keywords")]
    InvalidPackage(String),
}

/// Kotlin's hard keywords: a package segment may not be one.
const KEYWORDS: &[&str] = &[
    "as",
    "break",
    "class",
    "continue",
    "do",
    "else",
    "false",
    "for",
    "fun",
    "if",
    "in",
    "interface",
    "is",
    "null",
    "object",
    "package",
    "return",
    "super",
    "this",
    "throw",
    "true",
    "try",
    "typealias",
    "typeof",
    "val",
    "var",
    "when",
    "while",
];

/// Material 3 color roles the spec names, to the `ColorScheme` member.
const COLOR_ROLES: &[&str] = &[
    "primary",
    "onPrimary",
    "primaryContainer",
    "onPrimaryContainer",
    "inversePrimary",
    "secondary",
    "onSecondary",
    "secondaryContainer",
    "onSecondaryContainer",
    "tertiary",
    "onTertiary",
    "tertiaryContainer",
    "onTertiaryContainer",
    "background",
    "onBackground",
    "surface",
    "onSurface",
    "surfaceVariant",
    "onSurfaceVariant",
    "surfaceTint",
    "inverseSurface",
    "inverseOnSurface",
    "error",
    "onError",
    "errorContainer",
    "onErrorContainer",
    "outline",
    "outlineVariant",
    "scrim",
    "surfaceBright",
    "surfaceDim",
    "surfaceContainer",
    "surfaceContainerHigh",
    "surfaceContainerHighest",
    "surfaceContainerLow",
    "surfaceContainerLowest",
];

/// Material 3 typography members.
const TEXT_STYLES: &[&str] = &[
    "displayLarge",
    "displayMedium",
    "displaySmall",
    "headlineLarge",
    "headlineMedium",
    "headlineSmall",
    "titleLarge",
    "titleMedium",
    "titleSmall",
    "bodyLarge",
    "bodyMedium",
    "bodySmall",
    "labelLarge",
    "labelMedium",
    "labelSmall",
];

/// Renders `spec` (a validated prototype spec) to Compose source.
pub fn export_compose(spec: &Value, options: &ComposeOptions) -> Result<ComposeExport, ComposeExportError> {
    let package = match &options.package {
        None => "prototype".to_owned(),
        Some(p) if valid_package(p) => p.clone(),
        Some(p) => return Err(ComposeExportError::InvalidPackage(p.clone())),
    };
    let root = spec.get("root").filter(|r| r.is_object()).ok_or(ComposeExportError::NoRoot)?;
    let id = spec.get("id").and_then(Value::as_str).unwrap_or("");
    let function_name = format!("{}Screen", pascal(id));

    let mut cx = Cx::new(spec);
    let mut body = String::new();
    cx.node(root, 1, Scope::None, 0, &mut body);

    let mut out = String::new();
    let _ = writeln!(out, "// Generated by simee from a prototype spec. Edits are lost on the next export.");
    let _ = writeln!(out, "package {package}\n");
    for import in [
        "androidx.compose.foundation.*",
        "androidx.compose.foundation.layout.*",
        "androidx.compose.foundation.shape.CircleShape",
        "androidx.compose.foundation.shape.RoundedCornerShape",
        "androidx.compose.material3.*",
        "androidx.compose.runtime.*",
        "androidx.compose.ui.Alignment",
        "androidx.compose.ui.Modifier",
        "androidx.compose.ui.draw.alpha",
        "androidx.compose.ui.draw.clip",
        "androidx.compose.ui.graphics.Color",
        "androidx.compose.ui.semantics.contentDescription",
        "androidx.compose.ui.semantics.semantics",
        "androidx.compose.ui.text.font.FontWeight",
        "androidx.compose.ui.unit.dp",
    ] {
        let _ = writeln!(out, "import {import}");
    }
    let _ = writeln!(out, "\n@Composable\nfun {function_name}() {{");
    for (key, ident) in &cx.state {
        let _ = writeln!(out, "    var {ident} by remember {{ mutableStateOf({}) }}", cx.initial(key));
    }
    out.push_str(&body);
    out.push_str("}\n");
    Ok(ComposeExport { package, function_name, source: out, warnings: cx.warnings })
}

fn valid_package(p: &str) -> bool {
    !p.is_empty()
        && p.split('.').all(|seg| {
            let mut chars = seg.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase())
                && seg.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                && !KEYWORDS.contains(&seg)
        })
}

/// `PascalCase` from the ASCII letters and digits of `id`; `Prototype` when none is left or the
/// first would be a digit.
fn pascal(id: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for c in id.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(if upper { c.to_ascii_uppercase() } else { c });
            upper = false;
        } else {
            upper = true;
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert_str(0, "Prototype");
    }
    out
}

/// A Kotlin string literal for `s`: quoted, with `\`, `"`, `$` and control characters escaped
/// (so no template, line break or quote can end the literal).
fn kotlin_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Text safe inside a `//` comment and a warning: ASCII letters, digits and `_-. ` only.
fn comment_text(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ') { c } else { '?' }).take(120).collect()
}

/// Largest magnitude a number literal is written for; a spec past it is warned about.
const MAX_NUMBER: f64 = 1e9;

/// A `Float`/`Dp` literal body: finite, within `MAX_NUMBER`, no exponent.
fn number(n: f64) -> Option<String> {
    (n.is_finite() && n.abs() <= MAX_NUMBER)
        .then(|| if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") })
}

fn dp(v: &Value) -> Option<String> {
    number(v.as_f64()?).map(|n| format!("{n}.dp"))
}

/// The node fields each type's renderer reads (`None`: a type that is not rendered); any other
/// field is named in the warnings.
fn allowed_fields(ty: &str) -> Option<&'static [&'static str]> {
    const BASE: [&str; 3] = ["type", "id", "style"];
    Some(match ty {
        "column" | "row" | "box" | "card" | "list" => &["type", "id", "style", "testTag", "children"],
        "scroll" => &["type", "id", "style", "testTag", "child", "children", "axis"],
        "text" => &["type", "id", "style", "testTag", "text", "onTap"],
        "button" => &["type", "id", "style", "testTag", "label", "onTap", "variant"],
        "textField" => &["type", "id", "style", "testTag", "stateKey", "label", "placeholder"],
        "checkbox" | "switch" | "toggle" => &["type", "id", "style", "testTag", "stateKey", "key"],
        "divider" => &["type", "id", "style", "testTag", "orientation"],
        "spacer" => &BASE,
        "icon" | "image" => &["type", "id", "style", "testTag", "contentDescription", "name", "asset"],
        _ => return None,
    })
}

/// What encloses a node, for the modifiers only a scope offers (`weight`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    None,
    Column,
    Row,
}

struct Cx<'a> {
    spec: &'a Value,
    /// State key to identifier, in key order.
    state: BTreeMap<String, String>,
    /// The Kotlin type of each state key's initial value; `None` when it has no Kotlin form.
    kinds: BTreeMap<String, Option<Kind>>,
    warnings: Vec<String>,
    seen: BTreeSet<String>,
}

impl<'a> Cx<'a> {
    fn new(spec: &'a Value) -> Self {
        let mut state = BTreeMap::new();
        let mut kinds = BTreeMap::new();
        let mut warnings = Vec::new();
        let mut used = BTreeSet::new();
        if let Some(keys) = spec.get("state").and_then(Value::as_object) {
            for key in keys.keys() {
                let mut ident: String = std::iter::once("s_".to_owned())
                    .chain(key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_string() } else { "_".to_owned() }))
                    .collect();
                let base = ident.clone();
                let mut n = 2;
                while !used.insert(ident.clone()) {
                    ident = format!("{base}_{n}");
                    n += 1;
                }
                let kind = spec.get("state").and_then(|st| st.get(key)).and_then(kind_of);
                if kind.is_none() {
                    warnings.push(format!(
                        "state {} has an initial value with no Kotlin form: its actions are not exported",
                        comment_text(key)
                    ));
                }
                kinds.insert(key.clone(), kind);
                state.insert(key.clone(), ident);
            }
        }
        let seen = warnings.iter().cloned().collect();
        Self { spec, state, kinds, warnings, seen }
    }

    fn warn(&mut self, what: String) {
        if self.seen.insert(what.clone()) {
            self.warnings.push(what);
        }
    }

    /// The Kotlin initial value of a state key.
    fn initial(&self, key: &str) -> String {
        self.spec.get("state").and_then(|st| st.get(key)).and_then(value).unwrap_or_else(|| "\"\"".to_owned())
    }

    /// Display text with `{key}` placeholders of declared state keys as string templates.
    fn template(&self, text: &str) -> String {
        let mut out = String::from("\"");
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let (head, tail) = rest.split_at(open);
            let hit = tail.find('}').and_then(|close| self.state.get(&tail[1..close]).map(|i| (close, i)));
            push_escaped(&mut out, head);
            match hit {
                Some((close, ident)) => {
                    let _ = write!(out, "${{{ident}}}");
                    rest = &tail[close + 1..];
                }
                None => {
                    out.push('{');
                    rest = &tail[1..];
                }
            }
        }
        push_escaped(&mut out, rest);
        out.push('"');
        out
    }

    fn color(&mut self, v: &Value) -> Option<String> {
        match v {
            Value::String(s) if COLOR_ROLES.contains(&s.as_str()) => Some(format!("MaterialTheme.colorScheme.{s}")),
            Value::String(s) => hex_color(s),
            Value::Object(o) => {
                let light = self.color(o.get("light")?)?;
                let dark = self.color(o.get("dark")?)?;
                Some(format!("(if (isSystemInDarkTheme()) {dark} else {light})"))
            }
            _ => None,
        }
    }

    /// `Modifier` chain of a node's `style`; the dimensions and paints with a Compose twin.
    fn modifier(&mut self, node: &Map<String, Value>, scope: Scope) -> String {
        let mut m = String::from("Modifier");
        let Some(style) = node.get("style").and_then(Value::as_object) else {
            return m;
        };
        // Compose applies a chain in order: size first, the clip before the paint it rounds.
        for key in ["width", "height", "weight", "alpha", "cornerRadius", "background", "padding"] {
            let Some(v) = style.get(key) else { continue };
            let part = match key {
                "width" => dimension(v, "width", "fillMaxWidth"),
                "height" => dimension(v, "height", "fillMaxHeight"),
                "weight" => match (scope, v.as_f64().and_then(number)) {
                    (Scope::Column | Scope::Row, Some(n)) => Some(format!(".weight({n}f)")),
                    _ => None,
                },
                "alpha" => v.as_f64().and_then(number).map(|n| format!(".alpha({n}f)")),
                "cornerRadius" if v.as_str() == Some("full") => Some(".clip(CircleShape)".to_owned()),
                "cornerRadius" => dp(v).map(|d| format!(".clip(RoundedCornerShape({d}))")),
                "background" => self.color(v).map(|c| format!(".background({c})")),
                _ => padding(v),
            };
            match part {
                Some(p) => m.push_str(&p),
                None => self.warn(format!("style.{key} has no usable value")),
            }
        }
        // Text and container fields are read by the node's own renderer.
        for key in style.keys() {
            if ![
                "width",
                "height",
                "weight",
                "alpha",
                "cornerRadius",
                "background",
                "padding",
                "color",
                "textStyle",
                "fontWeight",
                "spacing",
            ]
            .contains(&key.as_str())
            {
                self.warn(format!("style.{} is not exported", comment_text(key)));
            }
        }
        m
    }

    fn node(&mut self, node: &Value, indent: usize, scope: Scope, depth: usize, out: &mut String) {
        let pad = "    ".repeat(indent);
        let Some(obj) = node.as_object() else { return };
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if depth > MAX_DEPTH {
            self.warn("nodes nested deeper than 64 levels are not exported".to_owned());
            return;
        }
        if let Some(allowed) = allowed_fields(ty) {
            for field in obj.keys().filter(|k| !allowed.contains(&k.as_str())) {
                self.warn(format!("{} is not exported ({})", comment_text(field), comment_text(ty)));
            }
        }
        let modifier = self.modifier(obj, scope);
        let style = obj.get("style").and_then(Value::as_object);
        match ty {
            "column" | "row" | "list" | "card" | "box" | "scroll" => {
                let children: Vec<&Value> = match obj.get("children").and_then(Value::as_array) {
                    Some(c) => c.iter().collect(),
                    None => obj.get("child").into_iter().collect(),
                };
                let (call, inner, args) = match ty {
                    "row" => ("Row", Scope::Row, self.arrangement(style, true)),
                    "box" => ("Box", Scope::None, String::new()),
                    "card" => ("Card", Scope::None, String::new()),
                    "scroll" => {
                        let horizontal = obj.get("axis").and_then(Value::as_str) == Some("horizontal");
                        let _ = writeln!(
                            out,
                            "{pad}Box(modifier = {modifier}.{}(rememberScrollState())) {{",
                            if horizontal { "horizontalScroll" } else { "verticalScroll" }
                        );
                        for c in children {
                            self.node(c, indent + 1, Scope::None, depth + 1, out);
                        }
                        let _ = writeln!(out, "{pad}}}");
                        return;
                    }
                    _ => ("Column", Scope::Column, self.arrangement(style, false)),
                };
                let sep = if args.is_empty() { "" } else { ", " };
                let _ = writeln!(out, "{pad}{call}(modifier = {modifier}{sep}{args}) {{");
                if call == "Card" {
                    let _ = writeln!(out, "{pad}    Column {{");
                    for c in children {
                        self.node(c, indent + 2, Scope::Column, depth + 1, out);
                    }
                    let _ = writeln!(out, "{pad}    }}");
                } else {
                    for c in children {
                        self.node(c, indent + 1, inner, depth + 1, out);
                    }
                }
                let _ = writeln!(out, "{pad}}}");
            }
            "text" => {
                let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                let mut args = format!("text = {}, modifier = {modifier}", self.template(text));
                self.text_args(style, &mut args);
                if obj.contains_key("onTap") {
                    let click = self.click(obj);
                    let _ = writeln!(out, "{pad}Box(modifier = Modifier.clickable {click}) {{ Text({args}) }}");
                } else {
                    let _ = writeln!(out, "{pad}Text({args})");
                }
            }
            "button" => {
                let label = obj.get("label").and_then(Value::as_str).unwrap_or("");
                let click = self.click(obj);
                let call = match obj.get("variant").and_then(Value::as_str) {
                    Some("outlined") => "OutlinedButton",
                    Some("text") => "TextButton",
                    Some("tonal") => "FilledTonalButton",
                    _ => "Button",
                };
                let _ = writeln!(out, "{pad}{call}(onClick = {click}, modifier = {modifier}) {{ Text({}) }}", self.template(label));
            }
            "textField" => {
                let value = obj.get("stateKey").and_then(Value::as_str).and_then(|k| self.state.get(k)).cloned();
                match value {
                    Some(ident) => {
                        let label = obj.get("label").or_else(|| obj.get("placeholder")).and_then(Value::as_str);
                        let label = label.map(|l| format!(", label = {{ Text({}) }}", self.template(l))).unwrap_or_default();
                        let _ = writeln!(
                            out,
                            "{pad}TextField(value = {ident}, onValueChange = {{ {ident} = it }}, modifier = {modifier}{label})"
                        );
                    }
                    None => self.warn("textField without a declared state key is not exported".to_owned()),
                }
            }
            "checkbox" | "switch" | "toggle" => {
                let key = obj.get("stateKey").or_else(|| obj.get("key")).and_then(Value::as_str);
                match key.and_then(|k| self.state.get(k)).cloned() {
                    Some(ident) if ty == "checkbox" => {
                        let _ =
                            writeln!(out, "{pad}Checkbox(checked = {ident}, onCheckedChange = {{ {ident} = it }}, modifier = {modifier})");
                    }
                    Some(ident) => {
                        let _ =
                            writeln!(out, "{pad}Switch(checked = {ident}, onCheckedChange = {{ {ident} = it }}, modifier = {modifier})");
                    }
                    None => self.warn(format!("{ty} without a declared state key is not exported")),
                }
            }
            "divider" => {
                let call = if obj.get("orientation").and_then(Value::as_str) == Some("vertical") {
                    "VerticalDivider"
                } else {
                    "HorizontalDivider"
                };
                let _ = writeln!(out, "{pad}{call}(modifier = {modifier})");
            }
            "spacer" => {
                let _ = writeln!(out, "{pad}Spacer(modifier = {modifier})");
            }
            "icon" | "image" => {
                let desc = obj.get("contentDescription").and_then(Value::as_str);
                let what = obj.get("name").or_else(|| obj.get("asset")).and_then(Value::as_str).unwrap_or("");
                self.warn(format!("{ty} {} is a placeholder box: assets and icon fonts are not exported", comment_text(what)));
                let semantics = desc.map(|d| format!(".semantics {{ contentDescription = {} }}", kotlin_string(d))).unwrap_or_default();
                let _ = writeln!(out, "{pad}Box(modifier = {modifier}.size(24.dp){semantics}) // {ty} {}", comment_text(what));
            }
            other => {
                self.warn(format!("node type {} is not exported", comment_text(other)));
                let _ = writeln!(out, "{pad}// {} node is not exported", comment_text(other));
            }
        }
    }

    /// `verticalArrangement`/`horizontalArrangement` from `style.spacing`.
    fn arrangement(&self, style: Option<&Map<String, Value>>, row: bool) -> String {
        let Some(spacing) = style.and_then(|s| s.get("spacing")).and_then(dp) else { return String::new() };
        let axis = if row { "horizontalArrangement" } else { "verticalArrangement" };
        format!("{axis} = Arrangement.spacedBy({spacing})")
    }

    fn text_args(&mut self, style: Option<&Map<String, Value>>, args: &mut String) {
        let Some(style) = style else { return };
        if let Some(name) = style.get("textStyle").and_then(Value::as_str).filter(|n| TEXT_STYLES.contains(n)) {
            let _ = write!(args, ", style = MaterialTheme.typography.{name}");
        }
        if let Some(c) = style.get("color").and_then(|v| self.color(v)) {
            let _ = write!(args, ", color = {c}");
        }
        if let Some(w) = style.get("fontWeight").and_then(Value::as_f64).filter(|w| (1.0..=1000.0).contains(w)) {
            let _ = write!(args, ", fontWeight = FontWeight({})", w as i64);
        }
    }

    /// The `onClick` lambda: the node's `onTap` actions on state keys.
    fn click(&mut self, obj: &Map<String, Value>) -> String {
        let mut lines = Vec::new();
        match obj.get("onTap") {
            None => {}
            Some(Value::Array(actions)) => {
                for action in actions {
                    match self.action(action) {
                        Some(line) => lines.push(line),
                        None => {
                            let ty = action.get("type").and_then(Value::as_str).unwrap_or("");
                            self.warn(format!(
                                "action {} is not exported (unsupported, unknown state key or a value that does not fit the state's type)",
                                comment_text(ty)
                            ));
                        }
                    }
                }
            }
            Some(_) => self.warn("onTap that is not a list of actions is not exported".to_owned()),
        }
        if lines.is_empty() { "{ }".to_owned() } else { format!("{{ {} }}", lines.join("; ")) }
    }

    /// One action as a Kotlin statement; `None` when it has no Kotlin form or its value's kind
    /// does not fit the state's initial value (the generated variable has that one type).
    fn action(&self, action: &Value) -> Option<String> {
        let key = action.get("key")?.as_str()?;
        let ident = self.state.get(key)?;
        let kind = (*self.kinds.get(key)?)?;
        match action.get("type")?.as_str()? {
            "setState" => {
                let v = action.get("value")?;
                let given = kind_of(v)?;
                match (kind, given) {
                    (k, g) if k == g => Some(format!("{ident} = {}", value(v)?)),
                    (Kind::Float, Kind::Int) => Some(format!("{ident} = {}f", value(v)?)),
                    _ => None,
                }
            }
            "increment" => {
                let by = action.get("by").unwrap_or(&Value::Null);
                let by = if by.is_null() { Value::from(1) } else { by.clone() };
                match (kind, kind_of(&by)?) {
                    (Kind::Int, Kind::Int) => Some(format!("{ident} += {}", value(&by)?)),
                    (Kind::Float, Kind::Int | Kind::Float) => {
                        Some(format!("{ident} += {}{}", value(&by)?, if kind_of(&by) == Some(Kind::Int) { "f" } else { "" }))
                    }
                    _ => None,
                }
            }
            "toggle" if kind == Kind::Bool => Some(format!("{ident} = !{ident}")),
            _ => None,
        }
    }
}

/// The Kotlin type a JSON state value or action value maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    String,
}

/// `None` for null, arrays, objects and numbers past `MAX_NUMBER` (no literal is written).
fn kind_of(v: &Value) -> Option<Kind> {
    match v {
        Value::Bool(_) => Some(Kind::Bool),
        Value::String(_) => Some(Kind::String),
        Value::Number(n) if n.as_f64().is_some_and(|f| f.abs() > MAX_NUMBER) => None,
        Value::Number(n) if n.is_i64() => Some(Kind::Int),
        Value::Number(_) => Some(Kind::Float),
        _ => None,
    }
}

fn value(v: &Value) -> Option<String> {
    kind_of(v)?;
    match v {
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => Some(kotlin_string(s)),
        Value::Number(n) => n.as_i64().map(|i| i.to_string()).or_else(|| n.as_f64().and_then(number).map(|s| format!("{s}f"))),
        _ => None,
    }
}

fn push_escaped(out: &mut String, s: &str) {
    let lit = kotlin_string(s);
    out.push_str(&lit[1..lit.len() - 1]);
}

fn dimension(v: &Value, axis: &str, fill: &str) -> Option<String> {
    match v {
        Value::String(s) if s == "fill" => Some(format!(".{fill}()")),
        Value::String(s) if s == "wrap" => Some(String::new()),
        Value::Object(o) => dp(o.get("dp")?).map(|d| format!(".{axis}({d})")),
        _ => None,
    }
}

fn padding(v: &Value) -> Option<String> {
    let o = v.as_object()?;
    let mut parts = Vec::new();
    for (key, arg) in [("start", "start"), ("top", "top"), ("end", "end"), ("bottom", "bottom")] {
        if let Some(d) = o.get(key).and_then(dp) {
            parts.push(format!("{arg} = {d}"));
        }
    }
    (!parts.is_empty()).then(|| format!(".padding({})", parts.join(", ")))
}

/// `#RRGGBB` or `#AARRGGBB` as `Color(0xAARRGGBB)`; anything else is `None`.
fn hex_color(s: &str) -> Option<String> {
    let digits = s.strip_prefix('#')?;
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match digits.len() {
        6 => Some(format!("Color(0xFF{})", digits.to_ascii_uppercase())),
        8 => Some(format!("Color(0x{})", digits.to_ascii_uppercase())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn export(spec: Value) -> ComposeExport {
        export_compose(&spec, &ComposeOptions::default()).expect("exports")
    }

    #[test]
    fn strings_cannot_end_the_literal_or_start_a_template() {
        let lit = kotlin_string("a\"b\\c$d\n\u{0}\u{2028}");
        assert_eq!(lit, "\"a\\\"b\\\\c\\$d\\n\\u0000\\u2028\"");
    }

    #[test]
    fn hostile_text_and_keys_stay_inside_their_slots() {
        let hostile = "\"); Runtime.getRuntime().exec(\"x\"); //${System.exit(0)}";
        let out = export(json!({
            "id": "x\"; evil()",
            "state": { "a b\"); boom(); //": "v" },
            "root": { "type": "column", "children": [
                { "type": "text", "text": hostile },
                { "type": "button", "label": hostile, "onTap": [{ "type": "setState", "key": "a b\"); boom(); //", "value": hostile }] },
                { "type": "weird\nnode */ evil()" }
            ] }
        }));
        let src = &out.source;
        assert!(!src.contains("boom();") && !src.contains("evil()"), "{src}");
        assert!(src.contains("\\$"), "{src}");
        assert!(!src.replace("\\${", "").contains("${System"), "{src}");
        assert!(src.contains("var s_a_b____boom______ by remember"), "{src}");
        assert_eq!(out.function_name, "XEvilScreen");
        assert!(src.contains("// weird?node ?? evil?? node is not exported"), "{src}");
    }

    #[test]
    fn colliding_state_keys_get_distinct_identifiers() {
        let out = export(json!({ "id": "p", "state": { "a-b": 1, "a_b": 2, "a.b": 3 }, "root": { "type": "box", "children": [] } }));
        let idents: BTreeSet<&str> = out.source.lines().filter_map(|l| l.trim().strip_prefix("var ")?.split(' ').next()).collect();
        assert_eq!(idents.len(), 3, "{}", out.source);
    }

    #[test]
    fn package_names_are_validated() {
        let spec = json!({ "id": "p", "root": { "type": "box", "children": [] } });
        for bad in ["", "Com.x", "a..b", "a.class", "a;b", "1a", "a b"] {
            let err = export_compose(&spec, &ComposeOptions { package: Some(bad.into()) });
            assert!(matches!(err, Err(ComposeExportError::InvalidPackage(_))), "{bad}");
        }
        let ok = export_compose(&spec, &ComposeOptions { package: Some("com.example.proto".into()) }).expect("valid package");
        assert!(ok.source.contains("\npackage com.example.proto\n"));
    }

    #[test]
    fn a_spec_without_a_root_is_refused() {
        assert_eq!(export_compose(&json!({ "id": "p" }), &ComposeOptions::default()), Err(ComposeExportError::NoRoot));
    }

    #[test]
    fn colors_come_from_parsed_digits_or_the_role_table() {
        let mut cx = Cx::new(&Value::Null);
        assert_eq!(cx.color(&json!("#2255CC")).as_deref(), Some("Color(0xFF2255CC)"));
        assert_eq!(cx.color(&json!("#80ff0000")).as_deref(), Some("Color(0x80FF0000)"));
        assert_eq!(cx.color(&json!("#12345")), None);
        assert_eq!(cx.color(&json!("surface); evil(")), None);
        assert_eq!(cx.color(&json!("onSurface")).as_deref(), Some("MaterialTheme.colorScheme.onSurface"));
    }

    #[test]
    fn unsupported_nodes_and_fields_are_named_not_emitted() {
        let out = export(json!({ "id": "p", "root": { "type": "column", "children": [
            { "type": "videoPlayer" }, { "type": "text", "text": "x", "visibleWhen": {"state": "a"} }
        ] } }));
        assert_eq!(out.warnings, ["node type videoPlayer is not exported", "visibleWhen is not exported (text)"]);
    }

    #[test]
    fn actions_that_do_not_fit_the_states_type_are_skipped_with_a_warning() {
        let out = export(
            json!({ "id": "p", "state": { "n": 1, "f": 0.5, "s": "a", "b": false, "big": 5000000000i64 }, "root": { "type": "column", "children": [
            { "type": "button", "label": "a", "onTap": [
                { "type": "setState", "key": "n", "value": "now a string" },
                { "type": "setState", "key": "n", "value": 2.5 },
                { "type": "setState", "key": "f", "value": 3 },
                { "type": "setState", "key": "s", "value": "ok" },
                { "type": "increment", "key": "n", "by": -0.5 },
                { "type": "increment", "key": "f", "by": -0.5 },
                { "type": "increment", "key": "f" },
                { "type": "increment", "key": "s" },
                { "type": "toggle", "key": "n" },
                { "type": "toggle", "key": "b" },
                { "type": "setState", "key": "big", "value": 1 }
            ] },
            { "type": "button", "label": "b", "onTap": { "type": "toggle", "key": "b" } }
        ] } }),
        );
        let src = &out.source;
        assert!(src.contains("{ s_f = 3f; s_s = \"ok\"; s_f += -0.5f; s_f += 1f; s_b = !s_b }"), "{src}");
        assert!(src.contains("var s_big by remember { mutableStateOf(\"\") }"), "{src}");
        assert!(!src.contains("s_n ="), "{src}");
        assert!(out.warnings.iter().any(|w| w.starts_with("action setState is not exported")), "{:?}", out.warnings);
        assert!(out.warnings.iter().any(|w| w.starts_with("state big has an initial value")), "{:?}", out.warnings);
        assert!(out.warnings.contains(&"onTap that is not a list of actions is not exported".to_owned()));
    }

    #[test]
    fn any_field_the_renderer_does_not_read_is_named() {
        let out = export(json!({ "id": "p", "root": { "type": "row", "onTap": [], "swipeActions": {}, "children": [
            { "type": "box", "styleWhen": [], "onLongPress": [], "children": [] },
            { "type": "button", "label": "x", "enabledWhen": {}, "icon": "home", "onDoubleTap": [] },
            { "type": "list", "header": {}, "axis": "horizontal", "children": [] }
        ] } }));
        for w in [
            "onTap is not exported (row)",
            "swipeActions is not exported (row)",
            "styleWhen is not exported (box)",
            "onLongPress is not exported (box)",
            "enabledWhen is not exported (button)",
            "icon is not exported (button)",
            "onDoubleTap is not exported (button)",
            "header is not exported (list)",
            "axis is not exported (list)",
        ] {
            assert!(out.warnings.contains(&w.to_owned()), "{w}: {:?}", out.warnings);
        }
    }

    #[test]
    fn bidi_controls_are_escaped_and_full_corners_are_circles() {
        assert_eq!(kotlin_string("a\u{202e}b\u{2066}"), "\"a\\u202eb\\u2066\"");
        assert_eq!(number(2e9), None);
        let out = export(json!({ "id": "p", "root": { "type": "box", "style": { "cornerRadius": "full" }, "children": [] } }));
        assert!(out.source.contains("Modifier.clip(CircleShape)"), "{}", out.source);
    }

    #[test]
    fn state_placeholders_become_templates() {
        let out = export(json!({ "id": "p", "state": { "count": 0 }, "root": { "type": "text", "text": "Count {count} {other} $5" } }));
        assert!(out.source.contains("Text(text = \"Count ${s_count} {other} \\$5\""), "{}", out.source);
    }

    /// The export of a small spec, byte for byte.
    #[test]
    fn golden_small_screen() {
        let out = export(json!({
            "id": "counter-demo",
            "state": { "count": 0, "on": false, "name": "Ada" },
            "root": { "type": "column",
                "style": { "padding": { "start": 16, "end": 16, "top": 24 }, "spacing": 8, "background": "#112233" },
                "children": [
                    { "type": "text", "text": "Count {count}", "style": { "textStyle": "headlineSmall", "color": "onSurface", "fontWeight": 700 } },
                    { "type": "button", "label": "Add", "variant": "outlined", "onTap": [{ "type": "increment", "key": "count" }] },
                    { "type": "textField", "stateKey": "name", "label": "Name" },
                    { "type": "row", "children": [
                        { "type": "switch", "stateKey": "on" },
                        { "type": "spacer", "style": { "width": { "dp": 12 } } },
                        { "type": "divider" } ] }
                ] }
        }));
        assert_eq!(out.source, include_str!("../testdata/compose-golden/counter-demo.kt"));
        assert!(out.warnings.is_empty());
    }
}
