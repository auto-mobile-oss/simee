//! Tagged unions as Kotlin sealed classes and Swift enums with associated values.

use super::contract::Rule;
use super::render::{
    Context, Position, RenderField, capitalized, doc_lines, entry, escape, fits, kotlin_body, kotlin_class, kotlin_id, kotlin_property,
    model_name, refuse_validators_without_decoding, swift_coding_keys, swift_conforms, swift_decode, swift_decode_locals,
    swift_decoder_head, swift_id, swift_inheritance, swift_member, swift_optional, with_body,
};
use super::selection::{Language, Options};

struct Variant {
    name: String,
    /// Without the tag, which both languages write from the variant's name.
    fields: Vec<RenderField>,
}

impl Context<'_> {
    pub fn render_union(&mut self, name: &str, rule: &Rule, options: &Options) -> Result<(), String> {
        let tag = tag_field(name, rule)?;
        if self.language == Language::Kotlin && tag != "type" {
            return Err(format!(
                "Definition {name}: Kotlin tagged union requires tag field \"type\" to match classDiscriminator; found \"{tag}\""
            ));
        }
        let mut variants = Vec::with_capacity(rule.variants.len());
        for (variant, object) in &rule.variants {
            let mut object = object.clone();
            object.fields.retain(|(field, _)| field != tag);
            let fields = if !object.fields.is_empty() {
                self.render_fields(&format!("{name}{}", capitalized(variant)), &object, &[name], options, Some(variant))?
            } else if self.language == Language::Kotlin {
                Vec::new()
            } else {
                return Err(format!("Definition {name}.{variant}: variant without fields is unsupported"));
            };
            variants.push(Variant { name: variant.clone(), fields });
        }
        let type_name = model_name(name, options, self.language);
        self.output.push(String::new());
        self.output.extend(doc_lines(options.doc, self.language, ""));
        self.output.extend(match self.language {
            Language::Kotlin => kotlin_union(name, &type_name, variants, options)?,
            Language::Swift => swift_union(name, &type_name, tag, &variants, options)?,
        });
        Ok(())
    }
}

/// The field that says which variant a value is: in every variant, required, with the variant's
/// name as its only value.
fn tag_field<'a>(name: &str, rule: &'a Rule) -> Result<&'a str, String> {
    let Some((_, first)) = rule.variants.first() else {
        return Err(format!("Definition {name}: unsupported kind tagged; missing variants"));
    };
    let tags = |key: &str| {
        rule.variants.iter().all(|(variant, object)| {
            object.kind == "object"
                && object.fields.iter().any(|(field_name, field)| {
                    field_name == key
                        && !field.optional
                        && field.rule.kind == "enum"
                        && matches!(field.rule.values.as_deref(), Some([Some(value)]) if value == variant)
                })
        })
    };
    first
        .fields
        .iter()
        .map(|(key, _)| key.as_str())
        .find(|key| tags(key))
        .ok_or_else(|| format!("Definition {name}: tagged union has no consistent tag field"))
}

fn kotlin_union(name: &str, type_name: &str, mut variants: Vec<Variant>, options: &Options) -> Result<Vec<String>, String> {
    let mut lines = kotlin_base(type_name, &mut variants, options)?;
    let supertype = format!(" : {type_name}()");
    for variant in variants.iter().filter(|v| !options.kotlin_hand_written_variants.contains(&v.name.as_str())) {
        let class = entry(options.variant_names, &variant.name)
            .map_or_else(|| format!("Prototype{}{}", capitalized(&variant.name), capitalized(name)), str::to_owned);
        lines.push(String::new());
        lines.extend(doc_lines(entry(options.variant_docs, &variant.name), Language::Kotlin, ""));
        let annotations = [format!("@SerialName(\"{}\")", variant.name), "@Serializable".to_owned()];
        if variant.fields.is_empty() {
            let declaration = format!("data object {class}{supertype}");
            let single_line = format!("{} {declaration}", annotations.join(" "));
            if fits(&single_line) {
                lines.push(single_line);
            } else {
                lines.extend(annotations);
                lines.push(declaration);
            }
            continue;
        }
        lines.extend(annotations);
        let body = kotlin_body(&format!("{name}.{}", variant.name), &variant.fields, options)?;
        // ktfmt keeps a short class with one undocumented field on one line.
        match variant.fields.as_slice() {
            [field] if field.doc.is_none() && fits(&format!("data class {class}({}){supertype}", kotlin_property(field))) => {
                lines.extend(with_body(format!("data class {class}({}){supertype}", kotlin_property(field)), &body));
            }
            fields => lines.extend(kotlin_class(&class, fields, &supertype, &body)),
        }
    }
    Ok(lines)
}

/// The sealed class, with the shared fields as properties. It puts those first in each variant,
/// marked as overrides, and refuses a name no variant has or whose type differs between variants.
fn kotlin_base(type_name: &str, variants: &mut [Variant], options: &Options) -> Result<Vec<String>, String> {
    let shared = options.kotlin_base_fields;
    if shared.is_empty() {
        return Ok(vec![format!("@Serializable sealed class {type_name}")]);
    }
    let mut lines = vec!["@Serializable".to_owned(), format!("sealed class {type_name} {{")];
    for name in shared {
        let fields: Vec<&RenderField> = variants.iter().flat_map(|v| &v.fields).filter(|field| field.name == *name).collect();
        let Some(first) = fields.first() else {
            return Err(format!("Kotlin base {type_name}: unknown field {name}"));
        };
        if fields.iter().any(|field| field.type_name != first.type_name) {
            return Err(format!("Kotlin base {type_name}.{name}: types differ between variants"));
        }
        let in_all = fields.len() == variants.len();
        let nullable = !in_all || fields.iter().any(|field| field.optional && field.default.is_none());
        lines.extend(doc_lines(entry(options.kotlin_base_docs, name), Language::Kotlin, "  "));
        lines.push(format!(
            "  {} val {}: {}{}",
            if in_all { "abstract" } else { "open" },
            kotlin_id(name),
            first.type_name,
            if nullable { "?" } else { "" }
        ));
        if !in_all {
            lines.extend(["    get() = null".to_owned(), String::new()]);
        }
    }
    for variant in variants {
        for field in &mut variant.fields {
            field.overrides = shared.contains(&field.name.as_str());
        }
        variant.fields.sort_by_key(|field| shared.iter().position(|name| *name == field.name).unwrap_or(shared.len()));
    }
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.push("}".to_owned());
    Ok(lines)
}

fn argument(name: &str) -> String {
    escape(name, Language::Swift, Position::Argument)
}

/// `render` of each field, with a comma after all but the last.
fn comma_separated(fields: &[RenderField], render: impl Fn(&RenderField) -> String) -> Vec<String> {
    let last = fields.len().saturating_sub(1);
    fields.iter().enumerate().map(|(i, field)| format!("{}{}", render(field), if i < last { "," } else { "" })).collect()
}

fn swift_union(name: &str, type_name: &str, tag: &str, variants: &[Variant], options: &Options) -> Result<Vec<String>, String> {
    let mut lines = vec![format!("enum {type_name}{} {{", swift_inheritance(options))];
    for variant in variants {
        lines.extend(doc_lines(entry(options.variant_docs, &variant.name), Language::Swift, "    "));
        for field in &variant.fields {
            lines.extend(doc_lines(field.doc, Language::Swift, "    "));
        }
        let values: Vec<String> = variant.fields.iter().map(|f| format!("{}: {}", argument(&f.name), swift_optional(f))).collect();
        lines.push(format!("    case {}({})", swift_id(&variant.name), values.join(", ")));
        refuse_validators_without_decoding(&format!("{name}.{}", variant.name), &variant.fields, options)?;
    }
    let (decodes, encodes) = (swift_conforms(options, "Decodable"), swift_conforms(options, "Encodable"));
    if decodes || encodes {
        let mut keys = vec![tag];
        for field in variants.iter().flat_map(|variant| &variant.fields) {
            if !keys.contains(&field.name.as_str()) {
                keys.push(&field.name);
            }
        }
        lines.extend(swift_coding_keys(keys));
    }
    if decodes {
        lines.extend(swift_union_decoder(type_name, tag, variants));
    }
    if encodes {
        lines.extend(swift_union_encoder(tag, variants));
    }
    lines.push("}".to_owned());
    Ok(lines)
}

fn swift_union_decoder(type_name: &str, tag: &str, variants: &[Variant]) -> Vec<String> {
    let mut lines = Vec::from(swift_decoder_head());
    let tag = swift_member(tag);
    lines.push(format!("        let type = try container.decode(String.self, forKey: .{tag})"));
    lines.push("        switch type {".to_owned());
    for Variant { name, fields } in variants {
        lines.push(format!("        case \"{name}\":"));
        let case = swift_member(name);
        if fields.iter().any(|field| field.validator.is_some()) {
            lines.extend(swift_decode_locals(fields, "            "));
            lines.push(format!("            self = .{case}("));
            lines.extend(comma_separated(fields, |f| format!("                {}: {}", argument(&f.name), swift_id(&f.name))));
        } else {
            lines.push(format!("            self = try .{case}("));
            lines.extend(comma_separated(fields, |f| format!("                {}: container.{}", argument(&f.name), swift_decode(f))));
        }
        lines.push("            )".to_owned());
    }
    lines.extend([
        "        default:".to_owned(),
        "            throw DecodingError.dataCorruptedError(".to_owned(),
        format!("                forKey: .{tag},"),
        "                in: container,".to_owned(),
        format!("                debugDescription: \"Unknown {type_name} type \\(type)\""),
        "            )".to_owned(),
        "        }".to_owned(),
        "    }".to_owned(),
    ]);
    lines
}

fn swift_union_encoder(tag: &str, variants: &[Variant]) -> Vec<String> {
    let mut lines = [
        "",
        "    func encode(to encoder: Encoder) throws {",
        "        var container = encoder.container(keyedBy: CodingKeys.self)",
        "        switch self {",
    ]
    .map(str::to_owned)
    .to_vec();
    for Variant { name, fields } in variants {
        let bindings: Vec<String> = fields.iter().map(|f| format!("{}: {}", argument(&f.name), swift_id(&f.name))).collect();
        lines.push(format!("        case let .{}({}):", swift_member(name), bindings.join(", ")));
        lines.push(format!("            try container.encode(\"{name}\", forKey: .{})", swift_member(tag)));
        for field in fields {
            let method = if field.optional { "encodeIfPresent" } else { "encode" };
            lines.push(format!("            try container.{method}({}, forKey: .{})", swift_id(&field.name), swift_member(&field.name)));
        }
    }
    lines.extend(["        }".to_owned(), "    }".to_owned()]);
    lines
}
