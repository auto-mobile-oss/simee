//! Contract objects as Kotlin data classes and Swift structs: identifiers, field types, docs,
//! constructors and decoders. Unions are in `unions.rs`.

use std::collections::BTreeSet;

use super::contract::{Definitions, Rule};
use super::selection::{DEFAULT, Entries, Language, Options, Selection, TypedEntries};

const KOTLIN_KEYWORDS: &str = "as break class continue do else false for fun if in interface is null object package return super this throw \
    true try typealias typeof val var when while";
const SWIFT_KEYWORDS: &str = "associatedtype class deinit enum extension fileprivate func import init inout internal let operator \
    precedencegroup private protocol public rethrows static struct subscript typealias var break case catch \
    continue default defer do else fallthrough for guard if in repeat return switch throw where while Any as \
    false is nil self Self super throws true try _ Protocol Type";

/// ktfmt's line length, which decides whether a short declaration stays on one line.
const KOTLIN_COLUMNS: usize = 100;

pub fn fits(line: &str) -> bool {
    line.chars().count() <= KOTLIN_COLUMNS
}

/// Where a name is used: Swift reserves fewer words after a dot and in an argument label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Declaration,
    Member,
    Argument,
}

/// The name as an identifier, in backticks where the language reserves it. Wire strings are never escaped.
pub fn escape(name: &str, language: Language, position: Position) -> String {
    let reserved = match (language, position) {
        (Language::Kotlin, _) => KOTLIN_KEYWORDS,
        (Language::Swift, Position::Declaration) => SWIFT_KEYWORDS,
        (Language::Swift, Position::Member) => "self Type Protocol init",
        (Language::Swift, Position::Argument) => "inout var let",
    };
    if reserved.split(' ').any(|word| word == name) { format!("`{name}`") } else { name.to_owned() }
}

pub fn kotlin_id(name: &str) -> String {
    escape(name, Language::Kotlin, Position::Declaration)
}

pub fn swift_id(name: &str) -> String {
    escape(name, Language::Swift, Position::Declaration)
}

pub fn swift_member(name: &str) -> String {
    escape(name, Language::Swift, Position::Member)
}

pub fn capitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

pub fn model_name(name: &str, options: &Options, language: Language) -> String {
    let (renamed, prefix) = match language {
        Language::Kotlin => (options.kotlin_name, "Prototype"),
        Language::Swift => (options.swift_name, ""),
    };
    renamed.map_or_else(|| format!("{prefix}{}", capitalized(name)), str::to_owned)
}

/// A doc comment's lines, each after `indent`.
pub fn doc_lines(doc: Option<&str>, language: Language, indent: &str) -> Vec<String> {
    let Some(doc) = doc else { return Vec::new() };
    match language {
        Language::Swift => doc.lines().map(|line| format!("{indent}/// {line}")).collect(),
        Language::Kotlin if !doc.contains('\n') => vec![format!("{indent}/** {doc} */")],
        Language::Kotlin => {
            let mut lines = vec![format!("{indent}/**")];
            lines.extend(doc.lines().map(|line| format!("{indent} * {line}")));
            lines.push(format!("{indent} */"));
            lines
        }
    }
}

/// The text of `key` in a table of `(key, text)` rows.
pub fn entry(entries: Entries, key: &str) -> Option<&'static str> {
    entries.iter().find(|(name, _)| *name == key).map(|(_, text)| *text)
}

pub fn typed_entry(entries: TypedEntries, key: &str, language: Language) -> Option<&'static str> {
    entries.iter().find(|(name, of, _)| *name == key && *of == language).map(|(_, _, text)| *text)
}

/// One file being written: what to look names up in, and the lines so far.
pub struct Context<'a> {
    pub language: Language,
    pub definitions: &'a Definitions,
    pub selection: Selection<'a>,
    /// Types of definitions that no model is generated for, by definition name.
    pub refs: TypedEntries,
    pub kotlin_imports: BTreeSet<String>,
    pub output: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct RenderField {
    pub name: String,
    pub type_name: String,
    pub optional: bool,
    pub doc: Option<&'static str>,
    pub default: Option<&'static str>,
    pub validator: Option<&'static str>,
    /// The Kotlin sealed class declares it too.
    pub overrides: bool,
}

fn unsupported(path: &str, rule: &Rule) -> String {
    match &rule.name {
        Some(name) if rule.kind == "ref" => format!("Definition {path}: unsupported kind ref {name}"),
        _ => format!("Definition {path}: unsupported kind {}", rule.kind),
    }
}

impl<'a> Context<'a> {
    pub fn definition(&self, name: &str) -> Option<&Rule> {
        self.definitions.iter().find(|(key, _)| key == name).map(|(_, rule)| rule)
    }

    /// The options of a definition that this language gets a model of.
    fn selected(&self, name: &str) -> Option<&'a Options> {
        let selection = self.selection;
        selection.iter().find(|(key, _)| *key == name).map(|(_, options)| options).filter(|o| o.languages.contains(&self.language))
    }

    fn reference_type(&mut self, rule: &Rule, path: &str, visiting: &[&str]) -> Result<String, String> {
        let Some(name) = rule.name.as_deref() else { return Err(unsupported(path, rule)) };
        if let Some(options) = self.selected(name) {
            if self.language == Language::Swift {
                self.refuse_recursion(name, visiting, path)?;
            }
            return Ok(model_name(name, options, self.language));
        }
        if self.definition(name).is_some_and(Rule::is_string_enum) {
            return Ok("String".to_owned());
        }
        let external = typed_entry(self.refs, name, self.language).ok_or_else(|| unsupported(path, rule))?;
        if external == "JsonObject" {
            self.kotlin_imports.insert("kotlinx.serialization.json.JsonObject".to_owned());
        }
        Ok(external.to_owned())
    }

    /// A Swift struct can't hold itself, directly or through another generated model.
    fn refuse_recursion(&self, name: &str, visiting: &[&str], path: &str) -> Result<(), String> {
        if visiting.contains(&name) {
            return Err(format!("Definition {path}: recursive ref {name} is unsupported for Swift"));
        }
        let visiting = [visiting, &[name]].concat();
        self.definition(name).map_or(Ok(()), |rule| self.walk_refs(rule, &visiting, path))
    }

    fn walk_refs(&self, rule: &Rule, visiting: &[&str], path: &str) -> Result<(), String> {
        if let Some(name) = rule.name.as_deref().filter(|name| rule.kind == "ref" && self.selected(name).is_some()) {
            self.refuse_recursion(name, visiting, path)?;
        }
        let fields = rule.fields.iter().map(|(_, field)| &field.rule);
        let variants = rule.variants.iter().map(|(_, variant)| variant);
        rule.item.as_deref().into_iter().chain(fields).chain(variants).try_for_each(|rule| self.walk_refs(rule, visiting, path))
    }

    /// The type a rule maps to. An inline object is emitted as `nested_name` on the way, before its parent.
    fn field_type(&mut self, rule: &Rule, path: &str, nested_name: &str, visiting: &[&str]) -> Result<String, String> {
        let kotlin = self.language == Language::Kotlin;
        let pick = |kotlin_type: &str, swift_type: &str| Ok(if kotlin { kotlin_type } else { swift_type }.to_owned());
        match (rule.kind.as_str(), rule.item.as_deref()) {
            // The import follows from the type's name (`render_fields`).
            ("json", _) => pick("JsonElement", "JSONValue"),
            ("scalar", _) => pick("PrototypeScalar", "JSONValue"),
            ("boolean", _) => pick("Boolean", "Bool"),
            ("number", _) => Ok(if rule.integer { "Int" } else { "Double" }.to_owned()),
            ("string" | "key" | "boundKey" | "pointer", _) => Ok("String".to_owned()),
            ("enum", _) if rule.is_string_enum() => Ok("String".to_owned()),
            ("ref", _) => self.reference_type(rule, path, visiting),
            ("object", _) => {
                self.render_object(nested_name, rule, &DEFAULT, visiting)?;
                Ok(model_name(nested_name, &DEFAULT, self.language))
            }
            ("record", Some(item)) => {
                let item = self.field_type(item, path, nested_name, visiting)?;
                Ok(if kotlin { format!("Map<String, {item}>") } else { format!("[String: {item}]") })
            }
            ("array", Some(item)) if item.kind != "array" => {
                let item = self.field_type(item, path, nested_name, visiting)?;
                Ok(if kotlin { format!("List<{item}>") } else { format!("[{item}]") })
            }
            _ => Err(unsupported(path, rule)),
        }
    }

    /// The fields of an object, or of a union's `variant`, whose option keys are `variant.field`.
    pub fn render_fields(
        &mut self,
        name: &str,
        rule: &Rule,
        visiting: &[&str],
        options: &Options,
        variant: Option<&str>,
    ) -> Result<Vec<RenderField>, String> {
        let language = self.language;
        let omitted = |field: &str| language == Language::Kotlin && options.omit_kotlin_fields.contains(&field);
        let fields: Vec<_> = rule.fields.iter().filter(|(field, _)| !omitted(field)).collect();
        if fields.is_empty() {
            return Err(format!("Definition {name}: empty objects are unsupported"));
        }
        let mut rendered = Vec::with_capacity(fields.len());
        for (field_name, field) in fields {
            let key = variant.map_or_else(|| field_name.clone(), |variant| format!("{variant}.{field_name}"));
            let option = |entries| typed_entry(entries, &key, language).or_else(|| typed_entry(entries, field_name, language));
            let default = option(options.field_defaults);
            if default.is_some() && language == Language::Swift {
                return Err(format!("Definition {name}.{field_name}: Swift field defaults are unsupported"));
            }
            if default.is_some_and(|value| !field.optional || value.trim() == "null") {
                return Err(format!("Definition {name}.{field_name}: defaults require an optional field and a non-null value"));
            }
            let type_name = match option(options.field_types) {
                Some(native) => native.to_owned(),
                None => {
                    let path = if variant.is_some() { key.clone() } else { format!("{name}.{field_name}") };
                    self.field_type(&field.rule, &path, &format!("{name}{}", capitalized(field_name)), visiting)?
                }
            };
            if language == Language::Kotlin {
                let words = type_name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                let json = words.filter(|word| matches!(*word, "JsonArray" | "JsonElement"));
                self.kotlin_imports.extend(json.map(|word| format!("kotlinx.serialization.json.{word}")));
            }
            rendered.push(RenderField {
                name: field_name.clone(),
                type_name,
                optional: field.optional,
                doc: entry(options.field_docs, &key).or_else(|| entry(options.field_docs, field_name)),
                default,
                validator: option(options.validators),
                overrides: false,
            });
        }
        Ok(rendered)
    }

    pub fn render_object(&mut self, name: &str, rule: &Rule, options: &Options, visiting: &[&str]) -> Result<(), String> {
        let mut fields = self.render_fields(name, rule, visiting, options, None)?;
        let type_name = model_name(name, options, self.language);
        let mut lines = vec![String::new()];
        lines.extend(doc_lines(options.doc, self.language, ""));
        match self.language {
            Language::Kotlin => {
                let order = options.kotlin_field_order;
                // Stable, so the fields it doesn't name keep the contract's order after the rest.
                fields.sort_by_key(|field| order.iter().position(|name| *name == field.name).unwrap_or(order.len()));
                lines.push("@Serializable".to_owned());
                lines.extend(kotlin_class(&type_name, &fields, "", &kotlin_body(name, &fields, options)?));
            }
            Language::Swift => {
                lines.push(format!("struct {type_name}{} {{", swift_inheritance(options)));
                lines.extend(swift_properties(&fields));
                lines.extend(swift_object_decoder(name, &fields, options)?);
                lines.push("}".to_owned());
            }
        }
        self.output.append(&mut lines);
        Ok(())
    }
}

pub fn kotlin_property(field: &RenderField) -> String {
    let modifier = if field.overrides { "override " } else { "" };
    format!("{modifier}val {}: {}", kotlin_id(&field.name), kotlin_parameter_type(field))
}

fn kotlin_parameter_type(field: &RenderField) -> String {
    match field.default {
        Some(default) => format!("{} = {default}", field.type_name),
        None => format!("{}{}", field.type_name, if field.optional { "? = null" } else { "" }),
    }
}

/// A data class with one constructor parameter per line; `suffix` is its supertype.
pub fn kotlin_class(type_name: &str, fields: &[RenderField], suffix: &str, body: &[String]) -> Vec<String> {
    let mut lines = vec![format!("data class {type_name}(")];
    for field in fields {
        lines.extend(doc_lines(field.doc, Language::Kotlin, "  "));
        lines.push(format!("  {},", kotlin_property(field)));
    }
    lines.extend(with_body(format!("){suffix}"), body));
    lines
}

/// `head`, and the body's lines in braces when there are any.
pub fn with_body(head: String, body: &[String]) -> Vec<String> {
    if body.is_empty() {
        return vec![head];
    }
    let mut lines = vec![format!("{head} {{")];
    lines.extend_from_slice(body);
    lines.push("}".to_owned());
    lines
}

/// A data class's body: the `String` constructors, then the validators' `init` block.
pub fn kotlin_body(name: &str, fields: &[RenderField], options: &Options) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for overload in options.kotlin_string_overloads {
        if !fields.iter().any(|field| field.name == *overload && field.type_name == "PrototypeModeValue") {
            return Err(format!("Definition {name}: String overload {overload} requires a PrototypeModeValue field"));
        }
        let parameters: Vec<String> = fields
            .iter()
            .map(|field| {
                let type_name = if field.name == *overload { "String".to_owned() } else { kotlin_parameter_type(field) };
                format!("{}: {type_name}", kotlin_id(&field.name))
            })
            .collect();
        let arguments: Vec<String> = fields
            .iter()
            .map(|field| {
                let id = kotlin_id(&field.name);
                if field.name == *overload { format!("PrototypeModeValue.Single({id})") } else { id }
            })
            .collect();
        let delegate = format!(" : this({})", arguments.join(", "));
        let single_line = format!("  constructor({}){delegate}", parameters.join(", "));
        if fits(&single_line) && !fields.iter().any(|field| field.optional) {
            lines.push(single_line);
        } else {
            lines.push("  constructor(".to_owned());
            lines.extend(parameters.iter().map(|parameter| format!("    {parameter},")));
            lines.push(format!("  ){delegate}"));
        }
    }
    let checks: Vec<String> =
        fields.iter().filter_map(|field| Some(format!("    {}({})", field.validator?, kotlin_id(&field.name)))).collect();
    if !checks.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("  init {".to_owned());
        lines.extend(checks);
        lines.push("  }".to_owned());
    }
    Ok(lines)
}

/// `: Codable, Equatable`, or nothing.
pub fn swift_inheritance(options: &Options) -> String {
    let conformances = options.swift_conformances;
    if conformances.is_empty() { String::new() } else { format!(": {}", conformances.join(", ")) }
}

pub fn swift_conforms(options: &Options, protocol: &str) -> bool {
    options.swift_conformances.iter().any(|name| *name == protocol || *name == "Codable")
}

pub fn swift_optional(field: &RenderField) -> String {
    format!("{}{}", field.type_name, if field.optional { "?" } else { "" })
}

/// `decode(T.self, forKey: .key)`, or `decodeIfPresent` for an optional field.
pub fn swift_decode(field: &RenderField) -> String {
    let method = if field.optional { "decodeIfPresent" } else { "decode" };
    format!("{method}({}.self, forKey: .{})", field.type_name, swift_member(&field.name))
}

fn swift_properties(fields: &[RenderField]) -> Vec<String> {
    let mut lines = Vec::new();
    for field in fields {
        lines.extend(doc_lines(field.doc, Language::Swift, "    "));
        lines.push(format!("    let {}: {}", swift_id(&field.name), swift_optional(field)));
    }
    lines
}

/// Every field decoded into a local, each validated before anything is assigned.
pub fn swift_decode_locals(fields: &[RenderField], indent: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for field in fields {
        let id = swift_id(&field.name);
        lines.push(format!("{indent}let {id} = try container.{}", swift_decode(field)));
        if let Some(validator) = field.validator {
            lines.push(format!("{indent}try {validator}({id}, forKey: .{}, in: container)", swift_member(&field.name)));
        }
    }
    lines
}

/// The coding keys of a struct or an enum.
pub fn swift_coding_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut lines = vec![String::new(), "    private enum CodingKeys: String, CodingKey {".to_owned()];
    lines.extend(keys.into_iter().map(|key| format!("        case {}", swift_id(key))));
    lines.push("    }".to_owned());
    lines
}

/// What opens every generated `init(from:)`.
pub fn swift_decoder_head() -> [String; 3] {
    ["", "    init(from decoder: Decoder) throws {", "        let container = try decoder.container(keyedBy: CodingKeys.self)"]
        .map(str::to_owned)
}

pub fn refuse_validators_without_decoding(name: &str, fields: &[RenderField], options: &Options) -> Result<(), String> {
    if fields.iter().any(|field| field.validator.is_some()) && !swift_conforms(options, "Decodable") {
        return Err(format!("Definition {name}: Swift validators require a Decodable conformance"));
    }
    Ok(())
}

/// The decoder of a struct with validators; the compiler writes the others.
fn swift_object_decoder(name: &str, fields: &[RenderField], options: &Options) -> Result<Vec<String>, String> {
    if fields.iter().all(|field| field.validator.is_none()) {
        return Ok(Vec::new());
    }
    refuse_validators_without_decoding(name, fields, options)?;
    let mut lines = swift_coding_keys(fields.iter().map(|field| field.name.as_str()));
    lines.extend(swift_decoder_head());
    lines.extend(swift_decode_locals(fields, "        "));
    lines.extend(fields.iter().map(|field| format!("        self.{} = {}", swift_member(&field.name), swift_id(&field.name))));
    lines.push("    }".to_owned());
    Ok(lines)
}
