//! The embed export: a prototype spec as an embed envelope, ported from AutoMobile's
//! `src/features/prototype/web/prototypeEmbedFormat.ts`, `prototypeEmbedGlyphs.ts` and
//! `prototypeEmbedResource.ts` at commit `1ccbc7d9eec2321e69a1ccf9269ce9f3fb703b76`
//! (kaeawc/auto-mobile, `main` on 2026-12-13). It is what `automobile:prototype/<id>/embed`
//! serves: `{"format":"automobile-prototype-embed","version":1,"requires":[..],"spec":{..},
//! "glyphs":{..},"iconMissing":[..]}`.
//!
//! Three inputs AutoMobile reads from places that are not ported yet are taken as arguments or
//! answered with a warning, never dropped silently:
//!
//! - The Material Icons glyph shapes (`materialIconGlyphs.ts`): the caller passes a
//!   [`GlyphSource`]. Without one, every glyph key is listed in `iconMissing`.
//! - Component expansion (`prototypeSpecForDevice`): a spec with `components` is scanned as
//!   written, so an icon named only inside a component is missed; the export says so.
//! - The runtime preflight capabilities (anchors, large budget, window chrome, dead taps): their
//!   capability names are not ported, so `requires` lacks them; the export says so.
//!
//! Object members come out in sorted order (`serde_json` sorts them), where AutoMobile keeps
//! the authored order; the envelope's own members keep AutoMobile's order. The output is
//! deterministic. [`embed_snippet`] also writes the page fragment that mounts an envelope with
//! `@kaeawc/auto-mobile-prototype-web`; the page bundle itself is an input, as in `web_export`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::Value;

use crate::bundle::sha256_hex;
use crate::capability::required_capabilities;
use crate::contract::{Rule, contract};
use crate::validate::icon_names;

/// The envelope's `format`.
pub const EMBED_FORMAT: &str = "automobile-prototype-embed";
/// The envelope's `version`.
pub const EMBED_VERSION: u32 = 1;

/// The contract's `iconVariant` values; anything else is `filled`, as on Android.
const VARIANTS: [&str; 5] = ["filled", "outlined", "rounded", "sharp", "twoTone"];
/// Deepest value nesting the glyph scan follows; the contract's own limit is far lower.
const MAX_DEPTH: usize = 256;
/// The SVG elements a glyph may use.
const SHAPE_TAGS: [&str; 7] = ["path", "circle", "rect", "ellipse", "line", "polygon", "polyline"];

/// One SVG shape of a glyph: a childless element and its attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphShape {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
}

/// Where glyphs come from: the shapes of a 24 x 24 viewBox, or `None` when the name has no glyph
/// in that variant or in `filled`.
pub trait GlyphSource {
    fn glyph(&self, name: &str, variant: &str) -> Option<Vec<GlyphShape>>;
}

/// A source with no glyphs: every key is reported in `iconMissing`.
pub struct NoGlyphs;

impl GlyphSource for NoGlyphs {
    fn glyph(&self, _: &str, _: &str) -> Option<Vec<GlyphShape>> {
        None
    }
}

/// An embed envelope and what came with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedExport {
    /// The envelope as compact JSON.
    pub text: String,
    /// SHA-256 of `text`, as hex.
    pub sha256: String,
    /// The capabilities the renderer must have, sorted.
    pub requires: Vec<String>,
    /// The `<variant>/<name>` keys with a glyph, sorted.
    pub glyph_keys: Vec<String>,
    /// The keys with no glyph, sorted.
    pub icon_missing: Vec<String>,
    /// What the envelope leaves out or could not compute, in first-seen order.
    pub warnings: Vec<String>,
}

fn variant_of(value: Option<&Value>) -> &'static str {
    value.and_then(Value::as_str).and_then(|v| VARIANTS.iter().find(|k| **k == v)).copied().unwrap_or("filled")
}

/// Walk state: the keys found, the variants icon objects use, and whether the depth cap hit.
struct Found {
    keys: BTreeSet<String>,
    variants: BTreeSet<&'static str>,
    too_deep: bool,
}

/// Glyphs a node draws without an `iconName` slot naming them (a filter chip's check, a
/// select's arrow, a date picker's arrows).
fn implicit(kind: &str, node: &Value) -> &'static [&'static str] {
    match kind {
        "chip" if node.get("stateKey").is_some_and(Value::is_string) => &["filled/check"],
        "segmentedButton" => &["filled/check"],
        "select" => &["filled/expand_more"],
        "datePicker" => &["filled/arrow_drop_down", "filled/chevron_left", "filled/chevron_right"],
        _ => &[],
    }
}

fn is_ref(rule: &Rule, name: &str) -> bool {
    rule.kind == "ref" && rule.name.as_deref() == Some(name)
}

fn walk(value: &Value, rule: &Rule, found: &mut Found, depth: usize) {
    if value.is_null() {
        return;
    }
    if depth > MAX_DEPTH {
        found.too_deep = true;
        return;
    }
    match rule.kind.as_str() {
        "ref" => {
            let name = rule.name.as_deref().unwrap_or_default();
            if name == "iconName" {
                if let Some(s) = value.as_str().filter(|s| icon_names().contains(*s)) {
                    found.keys.insert(format!("filled/{s}"));
                }
            } else if let Some(target) = contract().definition(name) {
                walk(value, target, found, depth + 1);
            }
        }
        "array" => {
            if let (Value::Array(items), Some(item)) = (value, &rule.item) {
                items.iter().for_each(|v| walk(v, item, found, depth + 1));
            }
        }
        "map" | "record" | "screenMap" => {
            if let (Value::Object(map), Some(item)) = (value, &rule.item) {
                map.values().for_each(|v| walk(v, item, found, depth + 1));
            }
        }
        "object" => walk_object(value, rule, found, depth),
        "tagged" => {
            let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
            if let Some(variant) = rule.variants.get(kind) {
                implicit(kind, value).iter().for_each(|k| {
                    found.keys.insert((*k).to_owned());
                });
                walk(value, variant, found, depth + 1);
            }
        }
        // Only iconName-valid strings are kept, so walking every option cannot add a foreign name.
        "choice" => rule.options.iter().for_each(|option| walk(value, option, found, depth + 1)),
        _ => {}
    }
}

fn walk_object(value: &Value, rule: &Rule, found: &mut Found, depth: usize) {
    let Value::Object(map) = value else { return };
    let variant_field = rule.fields.iter().find(|(_, f)| is_ref(&f.rule, "iconVariant")).map(|(k, _)| k.as_str());
    let variant = variant_field.map_or("filled", |k| variant_of(map.get(k)));
    if variant_field.is_some() {
        found.variants.insert(variant);
    }
    for (key, field) in &rule.fields {
        let Some(child) = map.get(key) else { continue };
        match child.as_str() {
            Some(name) if is_ref(&field.rule, "iconName") => {
                if icon_names().contains(name) {
                    found.keys.insert(format!("{variant}/{name}"));
                }
            }
            _ => walk(child, &field.rule, found, depth + 1),
        }
    }
}

/// Every iconName-valid string anywhere in a state map or data block.
fn reachable_names(value: &Value, names: &mut BTreeSet<String>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match value {
        Value::String(s) if icon_names().contains(s.as_str()) => {
            names.insert(s.clone());
        }
        Value::Array(items) => items.iter().for_each(|v| reachable_names(v, names, depth + 1)),
        Value::Object(map) => map.values().for_each(|v| reachable_names(v, names, depth + 1)),
        _ => {}
    }
}

/// The `<variant>/<name>` keys a spec can draw, sorted: every contract `iconName` slot in its own
/// variant, each glyph a node draws implicitly, and each iconName-valid string in `state` or
/// `data` in `filled` and in every variant an icon uses. The flag says the depth cap was hit.
fn glyph_keys(spec: &Value) -> (Vec<String>, bool) {
    let mut found = Found { keys: BTreeSet::new(), variants: BTreeSet::from(["filled"]), too_deep: false };
    if let Some(rule) = contract().definition("spec") {
        walk(spec, rule, &mut found, 0);
    }
    let mut names = BTreeSet::new();
    for block in ["state", "data"] {
        if let Some(v) = spec.get(block) {
            reachable_names(v, &mut names, 0);
        }
    }
    for name in &names {
        for variant in &found.variants {
            found.keys.insert(format!("{variant}/{name}"));
        }
    }
    (found.keys.into_iter().collect(), found.too_deep)
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// A glyph as SVG markup, or the reason it cannot be written (a tag outside the shape list, or an
/// attribute name outside `[a-z][a-z0-9-]*`, `viewBox` and `preserveAspectRatio`; attributes come out
/// sorted by name, as AutoMobile writes them).
fn shapes_markup(shapes: &[GlyphShape]) -> Result<String, String> {
    let mut out = String::new();
    for shape in shapes {
        if !SHAPE_TAGS.contains(&shape.tag.as_str()) {
            return Err(format!("the element {}", crate::export_common::comment_text(&shape.tag)));
        }
        write!(out, "<{}", shape.tag).ok();
        let mut attrs: Vec<&(String, String)> = shape.attrs.iter().collect();
        attrs.sort();
        if attrs.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err("a repeated attribute".into());
        }
        for (name, value) in attrs {
            let plain = matches!(name.as_str(), "viewBox" | "preserveAspectRatio")
                || (name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
            if !plain || name.starts_with("on") {
                return Err(format!("the attribute {}", crate::export_common::comment_text(name)));
            }
            write!(out, " {name}=\"").ok();
            escape_attr(value, &mut out);
            out.push('"');
        }
        write!(out, "></{}>", shape.tag).ok();
    }
    Ok(out)
}

/// The preflight capabilities a spec's window fields need (`prototype_window_chrome_v1` for a
/// fullscreen window with chrome `none`, `prototype_dead_tap_v1` for `deadTaps`), and the warning
/// for the two that are not computed (anchors and the large budget).
fn preflight(spec: &Value, warnings: &mut Vec<String>) -> Vec<String> {
    let window = spec.get("window");
    let fullscreen = window.and_then(|w| w.get("placement")).and_then(|p| p.get("type")).and_then(Value::as_str) == Some("fullscreen");
    let mut caps = Vec::new();
    if fullscreen && window.and_then(|w| w.get("chrome")).and_then(Value::as_str) == Some("none") {
        caps.push("prototype_window_chrome_v1".to_owned());
    }
    if window.and_then(|w| w.get("deadTaps")) == Some(&Value::Bool(true)) {
        caps.push("prototype_dead_tap_v1".to_owned());
    }
    warnings.push("requires lacks prototype_anchor_v1 and prototype_large_budget_v1: whether a spec needs them is not computed".into());
    caps
}

/// The spec as an embed envelope. `glyphs` supplies the icon shapes.
pub fn export_embed(spec: &Value, glyphs: &dyn GlyphSource) -> EmbedExport {
    let mut warnings = Vec::new();
    let mut requires: Vec<String> = required_capabilities(spec, None).into_iter().map(|r| r.capability).collect();
    requires.extend(preflight(spec, &mut warnings));
    requires.sort();
    requires.dedup();
    if spec.get("components").is_some_and(|c| c.as_object().is_none_or(|m| !m.is_empty())) {
        warnings.push("components are not expanded: an icon named only inside a component is missing from glyphs and iconMissing".into());
    }
    let (keys, too_deep) = glyph_keys(spec);
    if too_deep {
        warnings.push("the spec nests deeper than the glyph scan follows: some icons may be missing from glyphs and iconMissing".into());
    }
    let mut found = Vec::new();
    let mut missing = Vec::new();
    let mut markup = Vec::new();
    for key in keys {
        let (variant, name) = key.split_once('/').unwrap_or(("filled", key.as_str()));
        match glyphs.glyph(name, variant) {
            Some(shapes) => match shapes_markup(&shapes) {
                Ok(svg) => {
                    markup.push((key.clone(), svg));
                    found.push(key);
                }
                Err(why) => {
                    warnings.push(format!("the glyph {key} is left out: it holds {why}"));
                    missing.push(key);
                }
            },
            None => missing.push(key),
        }
    }
    let json = |v: &Value| serde_json::to_string(v).unwrap_or_default();
    let mut text = format!(
        "{{\"format\":{},\"version\":{EMBED_VERSION},\"requires\":{},\"spec\":{}",
        json(&Value::from(EMBED_FORMAT)),
        json(&Value::from(requires.clone())),
        json(spec)
    );
    if !markup.is_empty() {
        let map: serde_json::Map<String, Value> = markup.into_iter().map(|(k, v)| (k, Value::from(v))).collect();
        write!(text, ",\"glyphs\":{}", json(&Value::Object(map))).ok();
    }
    if !missing.is_empty() {
        write!(text, ",\"iconMissing\":{}", json(&Value::from(missing.clone()))).ok();
    }
    text.push('}');
    EmbedExport { sha256: sha256_hex(text.as_bytes()), text, requires, glyph_keys: found, icon_missing: missing, warnings }
}

/// What [`embed_snippet`] mounts the envelope with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetOptions {
    /// Where the page loads `@kaeawc/auto-mobile-prototype-web` from: an `https:` or `http:` URL,
    /// or a path starting with `/` (not `//`: that names any host), `./` or `../`. The package's bytes are not part of this crate.
    pub module_src: String,
    /// A device frame id: lowercase letters, digits and `-`.
    pub frame: String,
    /// Any of `rotate`, `zoom` and `screen`.
    pub controls: Vec<String>,
}

impl Default for SnippetOptions {
    fn default() -> Self {
        SnippetOptions {
            module_src: String::new(),
            frame: "pixel-9".into(),
            controls: vec!["rotate".into(), "zoom".into(), "screen".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SnippetError {
    #[error("module_src must be an http: or https: URL, or a path starting with /, ./ or ../, without spaces or control characters")]
    ModuleSrc,
    #[error("frame must be lowercase letters, digits and - (at most 64)")]
    Frame,
    #[error("controls may only name rotate, zoom and screen")]
    Controls,
}

/// Line separators and format controls (bidirectional marks and isolates, zero-width and joiner
/// characters, the byte order mark): written as escapes so no spec text reorders the page.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

/// A string as a JavaScript literal that is also safe inside an HTML `<script>` element: `<`, `>`,
/// `&`, U+2028 and U+2029 are written as `\u` escapes, and so is every control character and
/// bidirectional control.
fn js_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' | '>' | '&' | '\u{7f}' => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c if (c as u32) < 0x20 || is_invisible(c) => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The same escapes for a JSON text, which is a JavaScript expression and sits in a
/// `<script type="application/json">` element a page reads with `JSON.parse`.
fn json_in_script(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '<' | '>' | '&' => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c if is_invisible(c) => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out
}

/// The HTML fragment that draws an envelope: a host element, the envelope as inline JSON and a
/// module script calling `mount`. Nothing from the spec or the options reaches the markup
/// unescaped.
pub fn embed_snippet(export: &EmbedExport, options: &SnippetOptions) -> Result<String, SnippetError> {
    let src = &options.module_src;
    let url_ok = src.strip_prefix("https://").or_else(|| src.strip_prefix("http://")).is_some_and(|rest| !rest.is_empty())
        || (src.starts_with('/') && !src.starts_with("//") && !src.starts_with("/\\"))
        || src.starts_with("./")
        || src.starts_with("../");
    if !url_ok || src.chars().any(|c| c.is_whitespace() || c.is_control()) || src.len() > 2048 {
        return Err(SnippetError::ModuleSrc);
    }
    let frame = &options.frame;
    if frame.is_empty() || frame.len() > 64 || !frame.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(SnippetError::Frame);
    }
    if options.controls.iter().any(|c| !matches!(c.as_str(), "rotate" | "zoom" | "screen")) {
        return Err(SnippetError::Controls);
    }
    let controls = options.controls.iter().map(|c| js_string(c)).collect::<Vec<_>>().join(", ");
    Ok(format!(
        "<div id=\"prototype\" style=\"height: 640px\"></div>\n\
         <script type=\"application/json\" id=\"prototype-envelope\">{}</script>\n\
         <script type=\"module\">\n\
         import {{ mount }} from {};\n\
         mount(document.getElementById(\"prototype\"), {{\n  \
         spec: JSON.parse(document.getElementById(\"prototype-envelope\").textContent),\n  \
         frame: {},\n  controls: [{controls}],\n}});\n\
         </script>\n",
        json_in_script(&export.text),
        js_string(src),
        js_string(frame),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fake;
    impl GlyphSource for Fake {
        fn glyph(&self, name: &str, variant: &str) -> Option<Vec<GlyphShape>> {
            (name != "search").then(|| vec![GlyphShape { tag: "path".into(), attrs: vec![("d".into(), format!("M0 0 {name} {variant}"))] }])
        }
    }

    fn spec(root: Value) -> Value {
        json!({ "id": "t", "root": root })
    }

    #[test]
    fn envelope_members_keep_automobile_order() {
        let out = export_embed(&spec(json!({ "type": "text", "text": "hi" })), &NoGlyphs);
        assert!(out.text.starts_with("{\"format\":\"automobile-prototype-embed\",\"version\":1,\"requires\":["));
        assert!(!out.text.contains("glyphs") && !out.text.contains("iconMissing"));
        assert_eq!(out.sha256.len(), 64);
        assert_eq!(out, export_embed(&spec(json!({ "type": "text", "text": "hi" })), &NoGlyphs));
    }

    #[test]
    fn icon_slots_use_their_own_variant() {
        let s = spec(json!({ "type": "column", "children": [
            { "type": "icon", "name": "home", "variant": "outlined" },
            { "type": "icon", "name": "home" },
        ]}));
        let out = export_embed(&s, &Fake);
        assert_eq!(out.glyph_keys, ["filled/home", "outlined/home"]);
        assert!(out.text.contains("\"glyphs\":{\"filled/home\":\"<path d=\\\"M0 0 home filled\\\"></path>\""));
    }

    #[test]
    fn implicit_glyphs_and_state_names_are_listed() {
        let mut s = spec(json!({ "type": "column", "children": [
            { "type": "select", "stateKey": "pick", "options": [{ "label": "A", "value": "a" }] },
            { "type": "icon", "name": "star", "variant": "rounded" },
        ]}));
        s["state"] = json!({ "pick": "a", "last": "home" });
        let out = export_embed(&s, &NoGlyphs);
        assert!(out.glyph_keys.is_empty());
        for key in ["filled/expand_more", "filled/home", "rounded/home", "rounded/star"] {
            assert!(out.icon_missing.contains(&key.to_owned()), "{key} in {:?}", out.icon_missing);
        }
        assert!(out.text.contains("\"iconMissing\":["));
    }

    #[test]
    fn a_missing_glyph_is_reported_not_dropped() {
        let s = spec(json!({ "type": "icon", "name": "search" }));
        let out = export_embed(&s, &Fake);
        assert_eq!(out.icon_missing, ["filled/search"]);
        assert!(!out.text.contains("\"glyphs\""));
    }

    #[test]
    fn a_hostile_glyph_is_refused_with_a_warning() {
        struct Evil;
        impl GlyphSource for Evil {
            fn glyph(&self, _: &str, _: &str) -> Option<Vec<GlyphShape>> {
                Some(vec![GlyphShape { tag: "script".into(), attrs: vec![] }])
            }
        }
        struct EvilAttr;
        impl GlyphSource for EvilAttr {
            fn glyph(&self, _: &str, _: &str) -> Option<Vec<GlyphShape>> {
                Some(vec![GlyphShape { tag: "path".into(), attrs: vec![("onload".into(), "x".into())] }])
            }
        }
        let s = spec(json!({ "type": "icon", "name": "home" }));
        for out in [export_embed(&s, &Evil), export_embed(&s, &EvilAttr)] {
            assert_eq!(out.icon_missing, ["filled/home"]);
            assert!(out.warnings.iter().any(|w| w.starts_with("the glyph filled/home is left out")), "{:?}", out.warnings);
            assert!(!out.text.contains("script") && !out.text.contains("onload"));
        }
    }

    #[test]
    fn glyph_attributes_are_sorted_and_named_strictly() {
        let shape = |attrs: &[(&str, &str)]| GlyphShape {
            tag: "path".into(),
            attrs: attrs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        };
        let a = shapes_markup(&[shape(&[("fill", "none"), ("d", "M0"), ("viewBox", "0 0 24 24")])]).expect("ok");
        let b = shapes_markup(&[shape(&[("viewBox", "0 0 24 24"), ("d", "M0"), ("fill", "none")])]).expect("ok");
        assert_eq!(a, "<path d=\"M0\" fill=\"none\" viewBox=\"0 0 24 24\"></path>");
        assert_eq!(a, b);
        for bad in ["Fill", "1d", "a_b", "onclick", "d d", ""] {
            assert!(shapes_markup(&[shape(&[(bad, "x")])]).is_err(), "{bad:?}");
        }
        assert!(shapes_markup(&[shape(&[("d", "a"), ("d", "b")])]).is_err());
    }

    #[test]
    fn glyph_attribute_values_are_escaped() {
        let shapes = [GlyphShape { tag: "path".into(), attrs: vec![("d".into(), "\"><x onerror='1'>&".into())] }];
        assert_eq!(shapes_markup(&shapes).expect("ok"), "<path d=\"&quot;&gt;&lt;x onerror='1'&gt;&amp;\"></path>");
    }

    #[test]
    fn warnings_name_what_is_not_computed() {
        let mut s = spec(json!({ "type": "text", "text": "x" }));
        s["components"] = json!({ "Card": { "root": { "type": "icon", "name": "home" } } });
        s["window"] = json!({ "placement": { "type": "fullscreen" }, "chrome": "none", "deadTaps": true });
        let w = export_embed(&s, &NoGlyphs).warnings;
        assert!(w.iter().any(|w| w.starts_with("components are not expanded")));
        assert!(w.iter().any(|w| w.contains("prototype_anchor_v1 and prototype_large_budget_v1")));
        let requires = export_embed(&s, &NoGlyphs).requires;
        assert_eq!(requires, ["prototype_dead_tap_v1", "prototype_window_chrome_v1"]);
        s["window"] = json!({ "placement": { "type": "fullscreen" }, "chrome": "none" });
        assert_eq!(export_embed(&s, &NoGlyphs).requires, ["prototype_window_chrome_v1"]);
        s["window"] = json!({ "chrome": "none", "deadTaps": false });
        assert!(export_embed(&s, &NoGlyphs).requires.is_empty());
    }

    #[test]
    fn declared_requires_are_listed_sorted() {
        let mut s = spec(json!({ "type": "text", "text": "x" }));
        s["requires"] = json!(["zeta_v1", "alpha_v1", "zeta_v1"]);
        assert_eq!(export_embed(&s, &NoGlyphs).requires, ["alpha_v1", "zeta_v1"]);
    }

    const HOSTILE: &str = "a\"b\\c</script><!--\u{2028}\u{2029}\u{202e}\u{200f}\u{61c}\u{2060}'\n&";

    #[test]
    fn hostile_spec_text_stays_inside_the_json_script() {
        let out = export_embed(&spec(json!({ "type": "text", "text": HOSTILE })), &NoGlyphs);
        let page =
            embed_snippet(&out, &SnippetOptions { module_src: "https://example.com/p.js".into(), ..Default::default() }).expect("ok");
        // Only the three tags the snippet itself writes; none from the spec.
        assert_eq!(page.matches("<script").count(), 2);
        assert_eq!(page.matches("</script>").count(), 2);
        for bad in ["<!--", "\u{2028}", "\u{2029}", "\u{202e}", "\u{200f}", "\u{61c}", "\u{2060}"] {
            assert!(!page.contains(bad), "{bad:?} is escaped");
        }
        // The browser reads the escapes back: the JSON text parses to the same spec.
        let start = page.find("prototype-envelope\">").expect("ok") + "prototype-envelope\">".len();
        let end = page[start..].find("</script>").expect("ok") + start;
        let parsed: Value = serde_json::from_str(&page[start..end]).expect("ok");
        assert_eq!(parsed["spec"]["root"]["text"], HOSTILE);
    }

    #[test]
    fn hostile_options_are_refused_or_escaped() {
        let out = export_embed(&spec(json!({ "type": "text", "text": "x" })), &NoGlyphs);
        let with = |src: &str, frame: &str, controls: &[&str]| {
            embed_snippet(
                &out,
                &SnippetOptions { module_src: src.into(), frame: frame.into(), controls: controls.iter().map(|c| (*c).into()).collect() },
            )
        };
        assert_eq!(with("javascript:alert(1)", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("data:text/javascript,1", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("https://x/a b.js", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("https://", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("//evil.example/p.js", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("/\\evil.example/p.js", "pixel-9", &[]), Err(SnippetError::ModuleSrc));
        assert_eq!(with("/p.js", "pixel\"9", &[]), Err(SnippetError::Frame));
        assert_eq!(with("/p.js", "", &[]), Err(SnippetError::Frame));
        assert_eq!(with("/p.js", "pixel-9", &["rotate", "x\"]"]), Err(SnippetError::Controls));
        // A URL with quotes, `</script>` and a bidi control is a legal URL path: it is escaped, not refused.
        let page = with("https://x/\"</script>\u{202e}.js", "pixel-9", &["zoom"]).expect("ok");
        assert_eq!(page.matches("</script>").count(), 2);
        assert!(page.contains("https://x/\\\"\\u003c/script\\u003e\\u202e.js"));
        assert!(!page.contains('\u{202e}'));
    }

    #[test]
    fn js_strings_escape_every_control() {
        assert_eq!(
            js_string("a\u{0}\u{1f}\u{7f}\u{202e}\u{2067}\u{61c}\u{2060}\u{2064}"),
            "\"a\\u0000\\u001f\\u007f\\u202e\\u2067\\u061c\\u2060\\u2064\""
        );
    }
}
