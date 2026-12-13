//! The SwiftUI export: a prototype spec rendered to SwiftUI Swift source (iOS 15 or later).
//!
//! Pure and host-only: the spec value in, one `.swift` file's text out. It covers the same
//! nodes, style fields and actions as the Compose export (`column`, `row`, `box`, `card`,
//! `list`, `scroll`, `text`, `button`, `textField`, `checkbox`, `switch`, `divider`, `spacer`,
//! `icon`, `image`; `setState`, `increment` and `toggle` on state keys). Everything else is left
//! out of the source and named in [`SwiftUiExport::warnings`]. A node's `id` is identity only:
//! it is not written (the root spec's `id` names the view type).
//!
//! Nothing from the spec reaches the source unescaped: strings become single-line Swift string
//! literals (`\` first, so `\(` cannot start an interpolation; quotes, control characters and
//! bidirectional controls as `\u{..}`), state keys become `s_` identifiers of ASCII letters,
//! digits and `_` (never a keyword), colors are re-emitted from parsed hex digits, numbers from
//! parsed values, and enum-like names (text styles, color roles) are looked up in fixed tables.
//! A state value is typed (`Int`, `Double`, `Bool`, `String`) from its initial value, and an
//! action or control whose value does not fit that type is left out with a warning, so the
//! file compiles. A stack with more than ten children is split into `Group`s, which a
//! `ViewBuilder` needs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::export_common::{Kind, MAX_DEPTH, argb, comment_text, kind_of, number, pascal, state_idents};

/// A rendered SwiftUI file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwiftUiExport {
    /// The view's name, derived from the spec id (`Screen` suffix).
    pub type_name: String,
    /// The Swift source of the whole file.
    pub source: String,
    /// What the file leaves out: one line per skipped node type or field, in first-seen order.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SwiftUiExportError {
    #[error("the spec has no root node")]
    NoRoot,
}

/// The ColorScheme-independent SwiftUI color for each Material role the spec names; roles
/// without a counterpart (the tertiary family) are absent and warned about.
fn role_color(role: &str) -> Option<&'static str> {
    Some(match role {
        "primary" | "onPrimaryContainer" | "inversePrimary" | "surfaceTint" => "Color.accentColor",
        "primaryContainer" => "Color.accentColor.opacity(0.2)",
        "onPrimary" | "onSecondary" | "onError" => "Color.white",
        "secondary" | "onSecondaryContainer" | "onSurfaceVariant" | "outline" => "Color.secondary",
        "secondaryContainer" => "Color.secondary.opacity(0.2)",
        "outlineVariant" => "Color.secondary.opacity(0.4)",
        "background" | "surface" | "surfaceBright" | "inverseOnSurface" | "surfaceContainerLowest" => "Color(.systemBackground)",
        "surfaceVariant"
        | "surfaceDim"
        | "surfaceContainer"
        | "surfaceContainerLow"
        | "surfaceContainerHigh"
        | "surfaceContainerHighest" => "Color(.secondarySystemBackground)",
        "onBackground" | "onSurface" | "inverseSurface" => "Color.primary",
        "error" | "onErrorContainer" => "Color.red",
        "errorContainer" => "Color.red.opacity(0.2)",
        "scrim" => "Color.black",
        _ => return None,
    })
}

/// Material 3 typography names to the nearest Dynamic Type style.
fn font_style(name: &str) -> Option<&'static str> {
    Some(match name {
        "displayLarge" | "displayMedium" => ".largeTitle",
        "displaySmall" | "headlineLarge" => ".title",
        "headlineMedium" => ".title2",
        "headlineSmall" | "titleLarge" => ".title3",
        "titleMedium" => ".headline",
        "titleSmall" | "labelLarge" => ".subheadline",
        "bodyLarge" => ".body",
        "bodyMedium" => ".callout",
        "bodySmall" => ".footnote",
        "labelMedium" => ".caption",
        "labelSmall" => ".caption2",
        _ => return None,
    })
}

/// A CSS-style weight (1 to 1000) to the nearest `Font.Weight`.
fn font_weight(w: f64) -> Option<&'static str> {
    if !(1.0..=1000.0).contains(&w) {
        return None;
    }
    Some(match ((w / 100.0).round() as i64).clamp(1, 9) {
        1 => ".ultraLight",
        2 => ".thin",
        3 => ".light",
        4 => ".regular",
        5 => ".medium",
        6 => ".semibold",
        7 => ".bold",
        8 => ".heavy",
        _ => ".black",
    })
}

/// The node fields each type's renderer reads (`None`: a type that is not rendered); any other
/// field is named in the warnings.
fn allowed_fields(ty: &str) -> Option<&'static [&'static str]> {
    Some(match ty {
        "column" | "row" | "box" | "card" | "list" => &["type", "id", "style", "testTag", "children"],
        "scroll" => &["type", "id", "style", "testTag", "child", "children", "axis"],
        "text" => &["type", "id", "style", "testTag", "text", "onTap"],
        "button" => &["type", "id", "style", "testTag", "label", "onTap", "variant"],
        "textField" => &["type", "id", "style", "testTag", "stateKey", "label", "placeholder"],
        "checkbox" | "switch" | "toggle" => &["type", "id", "style", "testTag", "stateKey", "key"],
        "divider" => &["type", "id", "style", "testTag", "orientation"],
        "spacer" => &["type", "id", "style", "testTag"],
        "icon" | "image" => &["type", "id", "style", "testTag", "contentDescription", "name", "asset"],
        _ => return None,
    })
}

/// The `style` fields a node type's renderer reads; any other is named in the warnings.
fn style_fields(ty: &str) -> &'static [&'static str] {
    match ty {
        "text" | "button" => {
            &["width", "height", "weight", "alpha", "cornerRadius", "background", "padding", "color", "textStyle", "fontWeight"]
        }
        "column" | "row" | "list" | "card" | "scroll" => {
            &["width", "height", "weight", "alpha", "cornerRadius", "background", "padding", "spacing"]
        }
        _ => &["width", "height", "weight", "alpha", "cornerRadius", "background", "padding"],
    }
}

/// What encloses a node, for the modifiers only a stack offers (`weight`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    None,
    Column,
    Row,
}

/// A `ViewBuilder` takes at most ten children.
const BUILDER_LIMIT: usize = 10;

/// Nesting levels between extracted `part_N` properties.
const PART_EVERY: usize = 6;

/// Renders `spec` (a validated prototype spec) to SwiftUI source.
pub fn export_swiftui(spec: &Value) -> Result<SwiftUiExport, SwiftUiExportError> {
    let root = spec.get("root").filter(|r| r.is_object()).ok_or(SwiftUiExportError::NoRoot)?;
    let id = spec.get("id").and_then(Value::as_str).unwrap_or("");
    let type_name = format!("{}Screen", pascal(id));

    let mut cx = Cx::new(spec);
    let mut body = String::new();
    cx.node(root, 2, Scope::None, 0, &mut body);
    if body.lines().all(|l| l.trim().is_empty() || l.trim_start().starts_with("//")) {
        body.push_str("        EmptyView()\n");
    }

    let mut out = String::new();
    let _ = writeln!(out, "// Generated by simee from a prototype spec. Edits are lost on the next export.");
    let _ = writeln!(out, "// Requires iOS 15 or later.");
    let _ = writeln!(out, "import SwiftUI\n");
    let _ = writeln!(out, "struct {type_name}: View {{");
    for (key, ident) in &cx.state {
        let ty = match cx.kinds[key] {
            Some(Kind::Bool) => "Bool",
            Some(Kind::Int) => "Int",
            Some(Kind::Float) => "Double",
            Some(Kind::String) | None => "String",
        };
        let _ = writeln!(out, "    @State private var {ident}: {ty} = {}", cx.initial(key));
    }
    if cx.uses_scheme {
        let _ = writeln!(out, "    @Environment(\\.colorScheme) private var colorScheme");
    }
    if !cx.state.is_empty() || cx.uses_scheme {
        out.push('\n');
    }
    let _ = writeln!(out, "    var body: some View {{");
    out.push_str(&body);
    out.push_str("    }\n");
    for part in &cx.parts {
        out.push('\n');
        out.push_str(part);
    }
    out.push_str("}\n");
    Ok(SwiftUiExport { type_name, source: out, warnings: cx.warnings })
}

/// A Swift string literal for `s`: quoted, with `\`, `"`, control characters and invisible or
/// bidirectional formatting characters escaped (so no interpolation, line break or quote can end
/// or alter the literal, and no reordering hides its content).
fn swift_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    push_escaped(&mut out, s);
    out.push('"');
    out
}

fn push_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}'
                ) =>
            {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
}

struct Cx<'a> {
    spec: &'a Value,
    /// State key to identifier, in key order.
    state: BTreeMap<String, String>,
    /// The type of each state key's initial value; `None` when it has no Swift form.
    kinds: BTreeMap<String, Option<Kind>>,
    warnings: Vec<String>,
    seen: BTreeSet<String>,
    /// A color pair was written: the view reads the color scheme.
    uses_scheme: bool,
    /// Extracted deep subtrees, as property source, and the next one's number.
    parts: Vec<String>,
    next_part: usize,
}

impl<'a> Cx<'a> {
    fn new(spec: &'a Value) -> Self {
        let state = state_idents(spec);
        let mut kinds = BTreeMap::new();
        let mut warnings = Vec::new();
        for key in state.keys() {
            let kind = spec.get("state").and_then(|st| st.get(key)).and_then(kind_of);
            if kind.is_none() {
                warnings.push(format!("state {} has an initial value with no Swift form: its actions are not exported", comment_text(key)));
            }
            kinds.insert(key.clone(), kind);
        }
        let seen = warnings.iter().cloned().collect();
        Self { spec, state, kinds, warnings, seen, uses_scheme: false, parts: Vec::new(), next_part: 1 }
    }

    fn warn(&mut self, what: String) {
        if self.seen.insert(what.clone()) {
            self.warnings.push(what);
        }
    }

    /// The Swift initial value of a state key (its declared type is written beside it).
    fn initial(&self, key: &str) -> String {
        self.spec.get("state").and_then(|st| st.get(key)).and_then(value).unwrap_or_else(|| "\"\"".to_owned())
    }

    /// Display text with `{key}` placeholders of declared state keys as interpolations.
    fn template(&self, text: &str) -> String {
        let mut out = String::from("\"");
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let (head, tail) = rest.split_at(open);
            let hit = tail.find('}').and_then(|close| self.state.get(&tail[1..close]).map(|i| (close, i)));
            push_escaped(&mut out, head);
            match hit {
                Some((close, ident)) => {
                    let _ = write!(out, "\\({ident})");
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

    /// A `Color` expression, always spelled `Color...` so a light/dark pair type-checks.
    fn color(&mut self, v: &Value) -> Option<String> {
        match v {
            Value::String(s) if s.starts_with('#') => {
                argb(s).map(|[a, r, g, b]| format!("Color(.sRGB, red: {r} / 255, green: {g} / 255, blue: {b} / 255, opacity: {a} / 255)"))
            }
            Value::String(s) => role_color(s).map(str::to_owned),
            Value::Object(o) => {
                let light = self.color(o.get("light")?)?;
                let dark = self.color(o.get("dark")?)?;
                self.uses_scheme = true;
                Some(format!("(colorScheme == .dark ? {dark} : {light})"))
            }
            _ => None,
        }
    }

    /// The modifier lines of a node's `style`, innermost first (SwiftUI applies a chain in
    /// order, so the padding sits inside the frame, the frame inside the paint).
    fn style_modifiers(&mut self, node: &Map<String, Value>, ty: &str, scope: Scope) -> Vec<String> {
        let mut mods = Vec::new();
        let Some(style) = node.get("style").and_then(Value::as_object) else { return mods };
        for key in ["padding", "width", "height", "weight", "background", "cornerRadius", "alpha"] {
            let Some(v) = style.get(key) else { continue };
            let part: Option<Vec<String>> = match key {
                "padding" => padding(v),
                "width" => dimension(v, "width", "maxWidth", ".leading"),
                "height" => dimension(v, "height", "maxHeight", ".top"),
                "weight" => match (scope, v.as_f64().and_then(number)) {
                    (Scope::Row, Some(_)) => Some(vec![".frame(maxWidth: .infinity)".to_owned()]),
                    (Scope::Column, Some(_)) => Some(vec![".frame(maxHeight: .infinity)".to_owned()]),
                    _ => None,
                },
                "background" => self.color(v).map(|c| vec![format!(".background({c})")]),
                "cornerRadius" if v.as_str() == Some("full") => Some(vec![".clipShape(Capsule())".to_owned()]),
                "cornerRadius" => v.as_f64().and_then(number).map(|n| vec![format!(".clipShape(RoundedRectangle(cornerRadius: {n}))")]),
                _ => v.as_f64().and_then(number).map(|n| vec![format!(".opacity({n})")]),
            };
            match part {
                Some(p) => mods.extend(p),
                None => self.warn(format!("style.{key} has no usable value")),
            }
        }
        if style.contains_key("weight") && matches!(scope, Scope::Row | Scope::Column) {
            self.warn("style.weight fills the remaining space; its ratio is not exported".to_owned());
        }
        let read = style_fields(ty);
        for key in style.keys().filter(|k| !read.contains(&k.as_str())) {
            self.warn(format!("style.{} is not exported ({})", comment_text(key), comment_text(ty)));
        }
        mods
    }

    /// The `font`, `fontWeight` and `foregroundStyle` modifiers of a text-bearing node.
    fn text_modifiers(&mut self, style: Option<&Map<String, Value>>) -> Vec<String> {
        let mut mods = Vec::new();
        let Some(style) = style else { return mods };
        if let Some(v) = style.get("textStyle") {
            match v.as_str().and_then(font_style) {
                Some(f) => mods.push(format!(".font({f})")),
                None => self.warn("style.textStyle has no usable value".to_owned()),
            }
        }
        if let Some(v) = style.get("fontWeight") {
            match v.as_f64().and_then(font_weight) {
                Some(w) => mods.push(format!(".fontWeight({w})")),
                None => self.warn("style.fontWeight has no usable value".to_owned()),
            }
        }
        // `foregroundStyle` returns a `View`, so the `Text`-only modifiers come before it.
        if let Some(v) = style.get("color") {
            match self.color(v) {
                Some(c) => mods.push(format!(".foregroundStyle({c})")),
                None => self.warn("style.color has no usable value".to_owned()),
            }
        }
        mods
    }

    /// One node; a container at every `PART_EVERY`th level of nesting becomes its own
    /// `@ViewBuilder` property, because swiftc gives up type-checking a deeply nested expression.
    fn node(&mut self, node: &Value, indent: usize, scope: Scope, depth: usize, out: &mut String) {
        let container =
            node.get("type").and_then(Value::as_str).is_some_and(|t| matches!(t, "column" | "row" | "list" | "card" | "box" | "scroll"));
        if container && depth > 0 && depth.is_multiple_of(PART_EVERY) {
            let n = self.next_part;
            self.next_part += 1;
            let mut text = String::new();
            self.node_inner(node, 2, scope, depth, &mut text);
            self.parts.push(format!("    @ViewBuilder private var part_{n}: some View {{\n{text}    }}\n"));
            let _ = writeln!(out, "{}part_{n}", "    ".repeat(indent));
            return;
        }
        self.node_inner(node, indent, scope, depth, out);
    }

    fn node_inner(&mut self, node: &Value, indent: usize, scope: Scope, depth: usize, out: &mut String) {
        let pad = "    ".repeat(indent);
        let Some(obj) = node.as_object() else {
            self.warn("a node that is not an object is not exported".to_owned());
            return;
        };
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if depth > MAX_DEPTH {
            self.warn("nodes nested deeper than 64 levels are not exported".to_owned());
            return;
        }
        let Some(allowed) = allowed_fields(ty) else {
            self.warn(format!("node type {} is not exported", comment_text(ty)));
            let _ = writeln!(out, "{pad}// {} node is not exported", comment_text(ty));
            return;
        };
        for field in obj.keys().filter(|k| !allowed.contains(&k.as_str())) {
            self.warn(format!("{} is not exported ({})", comment_text(field), comment_text(ty)));
        }
        let style = obj.get("style").and_then(Value::as_object);
        // The node's own modifiers first, then the style's, then the test tag.
        let mut mods = Vec::new();
        match ty {
            "column" | "row" | "list" | "card" | "box" | "scroll" => {
                let children: Vec<&Value> = match obj.get("children").and_then(Value::as_array) {
                    Some(c) => c.iter().collect(),
                    None => obj.get("child").into_iter().collect(),
                };
                let spacing = style.and_then(|s| s.get("spacing"));
                let spacing = match spacing {
                    None => None,
                    Some(v) => match v.as_f64().and_then(number) {
                        Some(n) => Some(n),
                        None => {
                            self.warn("style.spacing has no usable value".to_owned());
                            None
                        }
                    },
                };
                let spaced = |lead: &str| match &spacing {
                    Some(n) => format!("{lead}spacing: {n}"),
                    None => String::new(),
                };
                let (open, inner) = match ty {
                    "row" => (if spacing.is_some() { format!("HStack({}) {{", spaced("")) } else { "HStack {".to_owned() }, Scope::Row),
                    "box" => ("ZStack(alignment: .topLeading) {".to_owned(), Scope::None),
                    "scroll" => {
                        let axis = if obj.get("axis").and_then(Value::as_str) == Some("horizontal") { ".horizontal" } else { ".vertical" };
                        let (stack, inner) = if axis == ".horizontal" {
                            (format!("HStack({})", spaced("")), Scope::Row)
                        } else {
                            (format!("VStack(alignment: .leading{})", spaced(", ")), Scope::Column)
                        };
                        let _ = writeln!(out, "{pad}ScrollView({axis}) {{");
                        let _ = writeln!(out, "{pad}    {stack} {{");
                        self.children(&children, indent + 2, inner, depth, out);
                        let _ = writeln!(out, "{pad}    }}");
                        let _ = writeln!(out, "{pad}}}");
                        self.finish(out, &pad, obj, ty, scope, mods);
                        return;
                    }
                    _ => (format!("VStack(alignment: .leading{}) {{", spaced(", ")), Scope::Column),
                };
                let _ = writeln!(out, "{pad}{open}");
                self.children(&children, indent + 1, inner, depth, out);
                let _ = writeln!(out, "{pad}}}");
                if ty == "card" {
                    mods.push(".background(Color.secondary.opacity(0.1))".to_owned());
                    mods.push(".clipShape(RoundedRectangle(cornerRadius: 12))".to_owned());
                }
            }
            "text" => {
                let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                let _ = writeln!(out, "{pad}Text(verbatim: {})", self.template(text));
                mods.extend(self.text_modifiers(style));
                if obj.contains_key("onTap") {
                    let click = self.click(obj);
                    mods.push(format!(".onTapGesture {click}"));
                }
            }
            "button" => {
                let label = obj.get("label").and_then(Value::as_str).unwrap_or("");
                let click = self.click(obj);
                let text_mods = self.text_modifiers(style);
                let _ = writeln!(out, "{pad}Button(action: {click}) {{");
                let _ = writeln!(out, "{pad}    Text(verbatim: {})", self.template(label));
                for m in &text_mods {
                    let _ = writeln!(out, "{pad}    {m}");
                }
                let _ = writeln!(out, "{pad}}}");
                match obj.get("variant").and_then(Value::as_str) {
                    Some("outlined") => {
                        mods.push(".buttonStyle(.plain)".to_owned());
                        mods.push(".overlay(RoundedRectangle(cornerRadius: 8).stroke(Color.accentColor))".to_owned());
                    }
                    Some("text") => mods.push(".buttonStyle(.plain)".to_owned()),
                    Some("tonal") => mods.push(".buttonStyle(.bordered)".to_owned()),
                    _ => mods.push(".buttonStyle(.borderedProminent)".to_owned()),
                }
            }
            "textField" => {
                let key = obj.get("stateKey").and_then(Value::as_str);
                match key.and_then(|k| Some((self.state.get(k)?.clone(), self.kinds.get(k).copied().flatten()))) {
                    Some((ident, Some(Kind::String))) => {
                        let label = obj.get("label").and_then(Value::as_str);
                        let prompt = obj.get("placeholder").and_then(Value::as_str);
                        let prompt_arg = prompt.map(|p| format!(", prompt: Text(verbatim: {})", self.template(p))).unwrap_or_default();
                        match (label, prompt) {
                            (None, None) => {
                                let _ = writeln!(out, "{pad}TextField(\"\", text: ${ident})");
                            }
                            _ => {
                                let title = label.map_or("EmptyView()".to_owned(), |l| format!("Text(verbatim: {})", self.template(l)));
                                let _ = writeln!(out, "{pad}TextField(text: ${ident}{prompt_arg}) {{ {title} }}");
                            }
                        }
                        mods.push(".textFieldStyle(.roundedBorder)".to_owned());
                    }
                    Some(_) => {
                        self.warn("textField on a state that is not a string is not exported".to_owned());
                        return;
                    }
                    None => {
                        self.warn("textField without a declared state key is not exported".to_owned());
                        return;
                    }
                }
            }
            "checkbox" | "switch" | "toggle" => {
                if obj.contains_key("stateKey") && obj.contains_key("key") {
                    self.warn(format!("key is ignored when stateKey is present ({})", comment_text(ty)));
                }
                let key = obj.get("stateKey").or_else(|| obj.get("key")).and_then(Value::as_str);
                match key.and_then(|k| Some((self.state.get(k)?.clone(), self.kinds.get(k).copied().flatten()))) {
                    Some((ident, Some(Kind::Bool))) => {
                        let _ = writeln!(out, "{pad}Toggle(isOn: ${ident}) {{ EmptyView() }}");
                        mods.push(".labelsHidden()".to_owned());
                    }
                    Some(_) => {
                        self.warn(format!("{} on a state that is not a boolean is not exported", comment_text(ty)));
                        return;
                    }
                    None => {
                        self.warn(format!("{} without a declared state key is not exported", comment_text(ty)));
                        return;
                    }
                }
            }
            "divider" => {
                if obj.get("orientation").and_then(Value::as_str) == Some("vertical") {
                    let _ = writeln!(out, "{pad}Rectangle()");
                    mods.push(".fill(Color.secondary.opacity(0.3))".to_owned());
                    mods.push(".frame(width: 1)".to_owned());
                } else {
                    let _ = writeln!(out, "{pad}Divider()");
                }
            }
            "spacer" => {
                let _ = writeln!(out, "{pad}Spacer()");
            }
            _ => {
                // icon, image: a placeholder box, as in the Compose export.
                let what = obj.get("name").or_else(|| obj.get("asset")).and_then(Value::as_str).unwrap_or("");
                self.warn(format!("{ty} {} is a placeholder box: assets and icon fonts are not exported", comment_text(what)));
                let _ = writeln!(out, "{pad}// {ty} {}", comment_text(what));
                let _ = writeln!(out, "{pad}Rectangle()");
                mods.push(".fill(Color.secondary.opacity(0.3))".to_owned());
                mods.push(".frame(width: 24, height: 24)".to_owned());
                if let Some(d) = obj.get("contentDescription").and_then(Value::as_str) {
                    mods.push(format!(".accessibilityLabel(Text(verbatim: {}))", swift_string(d)));
                }
            }
        }
        self.finish(out, &pad, obj, ty, scope, mods);
    }

    /// Writes the node's own modifier lines after its view, then the style's and the test tag's.
    fn finish(&mut self, out: &mut String, pad: &str, obj: &Map<String, Value>, ty: &str, scope: Scope, mut mods: Vec<String>) {
        mods.extend(self.style_modifiers(obj, ty, scope));
        if let Some(tag) = obj.get("testTag").and_then(Value::as_str) {
            mods.push(format!(".accessibilityIdentifier({})", swift_string(tag)));
        }
        for m in mods {
            let _ = writeln!(out, "{pad}    {m}");
        }
    }

    /// Children as view-builder content, in `Group`s of ten when there are more than ten.
    fn children(&mut self, kids: &[&Value], indent: usize, scope: Scope, depth: usize, out: &mut String) {
        let (mut layers, mut cap) = (0, BUILDER_LIMIT);
        while kids.len() > cap {
            layers += 1;
            cap *= BUILDER_LIMIT;
        }
        self.grouped(kids, layers, indent, scope, depth, out);
    }

    fn grouped(&mut self, kids: &[&Value], layers: u32, indent: usize, scope: Scope, depth: usize, out: &mut String) {
        if layers == 0 {
            for k in kids {
                self.node(k, indent, scope, depth + 1, out);
            }
            return;
        }
        let pad = "    ".repeat(indent);
        for chunk in kids.chunks(BUILDER_LIMIT.pow(layers)) {
            let _ = writeln!(out, "{pad}Group {{");
            self.grouped(chunk, layers - 1, indent + 1, scope, depth, out);
            let _ = writeln!(out, "{pad}}}");
        }
    }

    /// The closure of a node's `onTap` actions on state keys.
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

    /// One action as a Swift statement; `None` when it has no Swift form or its value's kind does
    /// not fit the state's declared type.
    fn action(&self, action: &Value) -> Option<String> {
        let key = action.get("key")?.as_str()?;
        let ident = self.state.get(key)?;
        let kind = (*self.kinds.get(key)?)?;
        match action.get("type")?.as_str()? {
            "setState" => {
                let v = action.get("value")?;
                match (kind, kind_of(v)?) {
                    (k, g) if k == g => Some(format!("{ident} = {}", value(v)?)),
                    (Kind::Float, Kind::Int) => Some(format!("{ident} = {}", value(v)?)),
                    _ => None,
                }
            }
            "increment" => {
                let by = action.get("by").unwrap_or(&Value::Null);
                let by = if by.is_null() { Value::from(1) } else { by.clone() };
                match (kind, kind_of(&by)?) {
                    (Kind::Int, Kind::Int) | (Kind::Float, Kind::Int | Kind::Float) => Some(format!("{ident} += {}", value(&by)?)),
                    _ => None,
                }
            }
            "toggle" if kind == Kind::Bool => Some(format!("{ident}.toggle()")),
            _ => None,
        }
    }
}

/// A Swift literal for a JSON state or action value; `None` for what has no literal.
fn value(v: &Value) -> Option<String> {
    kind_of(v)?;
    match v {
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => Some(swift_string(s)),
        Value::Number(n) => n.as_i64().map(|i| i.to_string()).or_else(|| n.as_f64().and_then(number)),
        _ => None,
    }
}

/// `width`/`height` as a frame: `fill` stretches (aligned to the leading edge), `wrap` is the
/// default, `{ "dp": n }` is fixed.
fn dimension(v: &Value, fixed: &str, fill: &str, align: &str) -> Option<Vec<String>> {
    match v {
        Value::String(s) if s == "fill" => Some(vec![format!(".frame({fill}: .infinity, alignment: {align})")]),
        Value::String(s) if s == "wrap" => Some(Vec::new()),
        Value::Object(o) => number(o.get("dp")?.as_f64()?).map(|n| vec![format!(".frame({fixed}: {n})")]),
        _ => None,
    }
}

fn padding(v: &Value) -> Option<Vec<String>> {
    let o = v.as_object()?;
    let parts: Vec<String> = [("start", ".leading"), ("top", ".top"), ("end", ".trailing"), ("bottom", ".bottom")]
        .into_iter()
        .filter_map(|(key, edge)| number(o.get(key)?.as_f64()?).map(|n| format!(".padding({edge}, {n})")))
        .collect();
    (!parts.is_empty()).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn export(spec: Value) -> SwiftUiExport {
        export_swiftui(&spec).expect("exports")
    }

    #[test]
    fn strings_cannot_end_the_literal_or_start_an_interpolation() {
        let lit = swift_string("a\"b\\(c)\n\r\t\u{0}\u{7f}\u{2028}\u{202e}\u{2066}\u{200f}\u{feff}");
        assert_eq!(lit, "\"a\\\"b\\\\(c)\\n\\r\\t\\0\\u{7f}\\u{2028}\\u{202e}\\u{2066}\\u{200f}\\u{feff}\"");
        // The backslash of `\(` is itself escaped, so the pair never reads as an interpolation.
        assert!(!lit.replace("\\\\", "").contains("\\("), "{lit}");
    }

    #[test]
    fn hostile_text_and_keys_stay_inside_their_slots() {
        let hostile = "\"); exit(0); \\(String(contentsOf: url)) //\u{202e}\n\"\"\"";
        let out = export(json!({
            "id": "x\"; evil()",
            "state": { "a b\"); boom(); //": "v", "class": 1, "func": true },
            "root": { "type": "column", "testTag": hostile, "children": [
                { "type": "text", "text": hostile },
                { "type": "button", "label": hostile, "onTap": [
                    { "type": "setState", "key": "a b\"); boom(); //", "value": hostile },
                    { "type": "toggle", "key": "func" }, { "type": "increment", "key": "class" }] },
                { "type": "image", "contentDescription": hostile, "name": hostile },
                { "type": "weird\nnode */ evil()" }
            ] }
        }));
        let src = &out.source;
        assert!(!src.contains("boom();") && !src.contains("evil()"), "{src}");
        assert!(!src.contains('\u{202e}') && !src.contains("\"\"\""), "{src}");
        // Every `\(` left in the file is an interpolation of one of our own identifiers.
        for (i, _) in src.match_indices("\\(") {
            let run = src[..i + 1].chars().rev().take_while(|&c| c == '\\').count();
            assert!(run % 2 == 0 || src[i + 2..].starts_with("s_"), "{src}");
        }
        assert!(src.contains("@State private var s_a_b____boom______: String = \"v\""), "{src}");
        assert!(src.contains("@State private var s_class: Int = 1") && src.contains("s_func.toggle()"), "{src}");
        assert_eq!(out.type_name, "XEvilScreen");
        assert!(src.contains("// weird?node ?? evil?? node is not exported"), "{src}");
        // No generated line outside a literal breaks the file: every line is code or a comment.
        assert!(src.lines().all(|l| !l.trim_start().starts_with('"')), "{src}");
    }

    #[test]
    fn no_identifier_is_a_swift_keyword() {
        let out = export(json!({ "id": "class", "state": { "class": 1, "self": 2, "Type": 3, "": 4 }, "root": { "type": "box" } }));
        assert_eq!(out.type_name, "ClassScreen");
        for line in out.source.lines().filter(|l| l.contains("@State")) {
            let ident = line.split("var ").nth(1).and_then(|r| r.split(':').next()).expect("ident");
            assert!(ident.starts_with("s_"), "{line}");
        }
    }

    #[test]
    fn a_spec_without_a_root_is_refused() {
        assert_eq!(export_swiftui(&json!({ "id": "p" })), Err(SwiftUiExportError::NoRoot));
    }

    #[test]
    fn colors_come_from_parsed_digits_or_the_role_table() {
        let mut cx = Cx::new(&Value::Null);
        assert_eq!(
            cx.color(&json!("#2255CC")).as_deref(),
            Some("Color(.sRGB, red: 34 / 255, green: 85 / 255, blue: 204 / 255, opacity: 255 / 255)")
        );
        assert_eq!(cx.color(&json!("#12345")), None);
        assert_eq!(cx.color(&json!("surface); evil(")), None);
        assert_eq!(cx.color(&json!("tertiary")), None);
        assert_eq!(cx.color(&json!("onSurface")).as_deref(), Some("Color.primary"));
        assert!(!cx.uses_scheme);
        let pair = cx.color(&json!({ "light": "#FFFFFF", "dark": "error" })).expect("pair");
        assert!(pair.starts_with("(colorScheme == .dark ? Color.red : Color(.sRGB"), "{pair}");
        assert!(cx.uses_scheme);
    }

    #[test]
    fn unsupported_nodes_and_fields_are_named_not_emitted() {
        let out = export(json!({ "id": "p", "root": { "type": "column", "children": [
            { "type": "videoPlayer" }, { "type": "text", "text": "x", "visibleWhen": {"state": "a"},
              "style": { "shadow": 3, "spacing": 4, "color": "nonsense", "textStyle": "huge", "fontWeight": 5000 } }
        ] } }));
        assert_eq!(
            out.warnings,
            [
                "node type videoPlayer is not exported",
                "visibleWhen is not exported (text)",
                "style.textStyle has no usable value",
                "style.fontWeight has no usable value",
                "style.color has no usable value",
                "style.shadow is not exported (text)",
                "style.spacing is not exported (text)",
            ]
        );
    }

    #[test]
    fn controls_and_actions_that_do_not_fit_the_states_type_are_skipped() {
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
            { "type": "textField", "stateKey": "n" },
            { "type": "switch", "stateKey": "s" },
            { "type": "checkbox", "stateKey": "b" },
            { "type": "textField", "stateKey": "s" }
        ] } }),
        );
        let src = &out.source;
        assert!(src.contains("Button(action: { s_f = 3; s_s = \"ok\"; s_f += -0.5; s_f += 1; s_b.toggle() }) {"), "{src}");
        assert!(src.contains("@State private var s_f: Double = 0.5") && src.contains("@State private var s_big: String = \"\""), "{src}");
        assert!(!src.contains("s_n ="), "{src}");
        assert_eq!(src.matches("TextField(").count(), 1, "{src}");
        assert_eq!(src.matches("Toggle(").count(), 1, "{src}");
        // A skipped control leaves no modifier behind to attach to its neighbor.
        assert!(!src.contains(".labelsHidden()\n            .textFieldStyle"), "{src}");
        for w in [
            "textField on a state that is not a string is not exported",
            "switch on a state that is not a boolean is not exported",
            "state big has an initial value with no Swift form: its actions are not exported",
        ] {
            assert!(out.warnings.contains(&w.to_owned()), "{w}: {:?}", out.warnings);
        }
    }

    #[test]
    fn any_field_the_renderer_does_not_read_is_named() {
        let out = export(json!({ "id": "p", "root": { "type": "row", "onTap": [], "swipeActions": {}, "children": [
            { "type": "box", "styleWhen": [], "style": { "spacing": 2 }, "children": [] },
            { "type": "button", "label": "x", "enabledWhen": {}, "icon": "home" },
            { "type": "list", "header": {}, "axis": "horizontal", "children": [] }
        ] } }));
        for w in [
            "onTap is not exported (row)",
            "swipeActions is not exported (row)",
            "styleWhen is not exported (box)",
            "style.spacing is not exported (box)",
            "enabledWhen is not exported (button)",
            "icon is not exported (button)",
            "header is not exported (list)",
            "axis is not exported (list)",
        ] {
            assert!(out.warnings.contains(&w.to_owned()), "{w}: {:?}", out.warnings);
        }
    }

    #[test]
    fn numbers_and_corners_are_bounded() {
        let out = export(json!({ "id": "p", "root": { "type": "column", "children": [
            { "type": "box", "style": { "cornerRadius": "full", "alpha": 0.5, "padding": { "start": 1e12 } } },
            { "type": "box", "style": { "cornerRadius": 1e300, "width": { "dp": 3e9 } } }
        ] } }));
        let src = &out.source;
        assert!(src.contains(".clipShape(Capsule())") && src.contains(".opacity(0.5)"), "{src}");
        assert!(!src.contains("e12") && !src.contains("e300") && !src.contains("3000000000"), "{src}");
        assert!(out.warnings.contains(&"style.cornerRadius has no usable value".to_owned()), "{:?}", out.warnings);
        assert!(out.warnings.contains(&"style.padding has no usable value".to_owned()), "{:?}", out.warnings);
    }

    #[test]
    fn more_than_ten_children_are_grouped() {
        let kids: Vec<Value> = (0..25).map(|i| json!({ "type": "text", "text": format!("t{i}") })).collect();
        let out = export(json!({ "id": "p", "root": { "type": "row", "children": kids } }));
        assert_eq!(out.source.matches("Group {").count(), 3, "{}", out.source);
        let many: Vec<Value> = (0..101).map(|i| json!({ "type": "text", "text": format!("t{i}") })).collect();
        let out = export(json!({ "id": "p", "root": { "type": "column", "children": many } }));
        assert_eq!(out.source.matches("Group {").count(), 13, "{}", out.source);
        assert_eq!(out.source.matches("Text(").count(), 101);
    }

    #[test]
    fn a_root_that_renders_nothing_is_an_empty_view() {
        let out = export(json!({ "id": "p", "root": { "type": "mystery" } }));
        assert!(out.source.contains("        // mystery node is not exported\n        EmptyView()\n"), "{}", out.source);
    }

    #[test]
    fn state_placeholders_become_interpolations() {
        let out =
            export(json!({ "id": "p", "state": { "count": 0 }, "root": { "type": "text", "text": "Count {count} {other} \\(x) $5" } }));
        assert!(out.source.contains("Text(verbatim: \"Count \\(s_count) {other} \\\\(x) $5\")"), "{}", out.source);
    }

    #[test]
    fn deep_nesting_is_split_into_parts() {
        let mut node = json!({ "type": "text", "text": "leaf" });
        for i in 0..20 {
            node = json!({ "type": if i % 2 == 0 { "column" } else { "scroll" }, "children": [node, "junk"] });
        }
        let out = export(json!({ "id": "deep", "root": node }));
        let src = &out.source;
        assert_eq!(src.matches("@ViewBuilder private var part_").count(), 3, "{src}");
        // No line is nested deeper than the bound allows a type checker.
        assert!(src.lines().all(|l| l.len() - l.trim_start().len() <= 4 * 22), "{src}");
        assert_eq!(src.matches("Text(verbatim: \"leaf\")").count(), 1);
        assert!(out.warnings.contains(&"a node that is not an object is not exported".to_owned()));
    }

    #[test]
    fn text_field_placeholder_and_key_conflicts_are_not_dropped() {
        let out = export(json!({ "id": "p", "state": { "a": "", "b": true }, "root": { "type": "column", "children": [
            { "type": "textField", "stateKey": "a", "label": "L", "placeholder": "P" },
            { "type": "textField", "stateKey": "a", "placeholder": "Only" },
            { "type": "switch", "stateKey": "b", "key": "a" }
        ] } }));
        let src = &out.source;
        assert!(src.contains("TextField(text: $s_a, prompt: Text(verbatim: \"P\")) { Text(verbatim: \"L\") }"), "{src}");
        assert!(src.contains("TextField(text: $s_a, prompt: Text(verbatim: \"Only\")) { EmptyView() }"), "{src}");
        assert!(out.warnings.contains(&"key is ignored when stateKey is present (switch)".to_owned()), "{:?}", out.warnings);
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
        assert_eq!(out.source, include_str!("../testdata/swiftui-golden/counter-demo.swift.txt"));
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }
}
