//! AutoMobile's generator tests, on small contracts, and the drift check of the two committed files.
#![allow(clippy::unwrap_used)]

use super::render::{Position, escape};
use super::selection::{DEFAULT, KOTLIN, Language::Kotlin, Language::Swift, Options, SWIFT};
use super::*;

const HEADER: &str = "// Generated from crates/sim-prototype/contract/prototype-spec-contract.json; do not edit.\n\
    // Regenerate: cargo xtask prototype-models\n";
const KOTLIN_HEADER: &str = "package dev.jasonpearson.automobile.protocol\n\nimport kotlinx.serialization.Serializable\n";

const POINT: &str = r#""point": {"kind": "object", "fields": {
    "count": {"rule": {"kind": "number", "integer": true}, "optional": false},
    "distance": {"rule": {"kind": "number", "integer": false}, "optional": true}
}}"#;

fn render_all(definitions: &str, selection: Selection<'_>, refs: TypedEntries) -> Result<Sources, String> {
    let definitions = contract::definitions(&format!("{{\"definitions\": {{{definitions}}}}}")).unwrap();
    render(&definitions, selection, refs)
}

/// The models of one definition named `sample`.
fn sample(rule: &str, options: Options) -> Result<Sources, String> {
    let selection = &[("sample", options)];
    render_all(&format!("\"sample\": {rule}"), selection, &[])
}

/// An object rule: `name: rule` pairs, a trailing `?` on the name for an optional field.
fn object(fields: &[(&str, &str)]) -> String {
    let field = |(name, rule): &(&str, &str)| {
        format!("\"{}\": {{\"rule\": {rule}, \"optional\": {}}}", name.trim_end_matches('?'), name.ends_with('?'))
    };
    format!("{{\"kind\": \"object\", \"fields\": {{{}}}}}", fields.iter().map(field).collect::<Vec<_>>().join(", "))
}

/// A tagged union whose variants carry their name in `type`.
fn union(variants: &[(&str, &[(&str, &str)])]) -> String {
    let variant = |(name, fields): &(&str, &[(&str, &str)])| {
        let tag = format!(r#"{{"kind": "enum", "values": ["{name}"]}}"#);
        format!("\"{name}\": {}", object(&[&[("type", tag.as_str())], *fields].concat()))
    };
    format!("{{\"kind\": \"tagged\", \"variants\": {{{}}}}}", variants.iter().map(variant).collect::<Vec<_>>().join(", "))
}

const STRING: &str = r#"{"kind": "string"}"#;
const BOOLEAN: &str = r#"{"kind": "boolean"}"#;
const CHOICE: &str = r#"{"kind": "choice"}"#;
const KOTLIN_ONLY: Options = Options { languages: KOTLIN, ..DEFAULT };

#[track_caller]
fn refused(result: Result<Sources, String>, message: &str) {
    let error = result.unwrap_err();
    assert!(error.contains(message), "{error}");
}

fn kotlin_file(imports: &str, models: &str) -> String {
    format!("{HEADER}package dev.jasonpearson.automobile.protocol\n\n{imports}\n{models}")
}

const SERIALIZABLE: &str = "import kotlinx.serialization.Serializable\n";
const UNION_IMPORTS: &str = "import kotlinx.serialization.SerialName\nimport kotlinx.serialization.Serializable\n";

// Included rather than read at run time: `scripts/ci-scope.py` follows `include_str!`, so CI runs these
// tests on a pull request that changes only one of the three.
const COMMITTED_CONTRACT: &str = include_str!("../../../crates/sim-prototype/contract/prototype-spec-contract.json");
const COMMITTED_KOTLIN: &str = include_str!(
    "../../../ondevice/android/protocol/src/main/kotlin/dev/jasonpearson/automobile/protocol/PrototypeSpecModels.generated.kt"
);
const COMMITTED_SWIFT: &str =
    include_str!("../../../ondevice/ios/prototype-agent/Sources/AutoMobilePrototypeAgentCore/PrototypeSpecModels.generated.swift");

const COMMITTED_CAPABILITIES: &str = include_str!("../../../crates/sim-prototype/contract/prototype-capabilities.json");
/// In the order `capabilities::render` writes them.
const COMMITTED_LISTS: [&str; 4] = [
    include_str!(
        "../../../ondevice/android/protocol/src/main/kotlin/dev/jasonpearson/automobile/protocol/PrototypeCapabilityLists.generated.kt"
    ),
    include_str!("../../../ondevice/ios/prototype-agent/Sources/AutoMobilePrototypeAgentCore/PrototypeCapabilityLists.generated.swift"),
    include_str!("../../../ondevice/android/prototype-app-shell/src/base/assets/capabilities.json"),
    include_str!("../../../ondevice/android/prototype-app-shell/map/src/main/assets/capabilities.json"),
];

#[test]
fn the_committed_capability_lists_are_current() {
    let lists = capabilities::render(COMMITTED_CAPABILITIES).unwrap();
    for ((path, text), committed) in lists.iter().zip(COMMITTED_LISTS) {
        assert_eq!(&committed.replace('\r', ""), text, "{}", report(&[(path, text)]));
    }
}

/// The drift check CI runs with the other tests.
#[test]
fn the_committed_models_are_current() {
    let expected = sources(COMMITTED_CONTRACT).unwrap();
    let committed = |path: &str| Some(if path == KOTLIN_OUTPUT { COMMITTED_KOTLIN } else { COMMITTED_SWIFT }.to_owned());
    let stale = stale(expected.files(), committed);
    assert!(stale.is_empty(), "{}", report(&stale));
}

#[test]
fn arguments_are_nothing_or_check() {
    let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(parse(&args(&[])), Ok(false));
    assert_eq!(parse(&args(&["--check"])), Ok(true));
    for bad in [args(&["--write"]), args(&["--check", "x"])] {
        assert_eq!(parse(&bad), Err(Failure::Usage(crate::usage())));
    }
    assert!(crate::usage().contains("cargo xtask prototype-models [--check]"));
}

#[test]
fn check_names_stale_and_missing_files_and_writes_nothing() {
    let root = std::env::temp_dir().join(format!("simee-prototype-models-{}", std::process::id()));
    let put = |path: &str, text: &str| {
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join(path), text).unwrap();
    };
    let read = |path: &str| std::fs::read_to_string(root.join(path));
    put(CONTRACT, COMMITTED_CONTRACT);
    put(capabilities::SOURCE, COMMITTED_CAPABILITIES);
    for (path, text) in capabilities::render(COMMITTED_CAPABILITIES).unwrap() {
        put(path, &text);
    }
    let stale = |path: &str| format!("{path} is stale; regenerate: cargo xtask prototype-models");

    assert_eq!(update(&root, true), Err(format!("{}\n{}", stale(KOTLIN_OUTPUT), stale(SWIFT_OUTPUT))));
    assert!(read(KOTLIN_OUTPUT).is_err() && read(SWIFT_OUTPUT).is_err());

    put(KOTLIN_OUTPUT, "");
    put(SWIFT_OUTPUT, "");
    assert_eq!(update(&root, false), Ok(format!("rewrote {KOTLIN_OUTPUT}\nrewrote {SWIFT_OUTPUT}")));
    let kotlin = read(KOTLIN_OUTPUT).unwrap();
    // A checkout with CRLF line endings is current, and stays as it is.
    let crlf = kotlin.replace('\n', "\r\n");
    put(KOTLIN_OUTPUT, &crlf);
    assert_eq!(update(&root, true), Ok("the prototype models are current".to_owned()));
    assert_eq!(update(&root, false), Ok("the prototype models are current".to_owned()));
    assert_eq!(read(KOTLIN_OUTPUT).unwrap(), crlf);

    let edited = format!("{kotlin}\n// stale\n");
    put(KOTLIN_OUTPUT, &edited);
    assert_eq!(update(&root, true), Err(stale(KOTLIN_OUTPUT)));
    assert_eq!(read(KOTLIN_OUTPUT).unwrap(), edited, "--check wrote the file");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_object_keeps_field_order_and_optionality() {
    let models = render_all(POINT, &[("point", DEFAULT)], &[]).unwrap();
    let kotlin = "@Serializable\ndata class PrototypePoint(\n  val count: Int,\n  val distance: Double? = null,\n)\n";
    assert_eq!(models.kotlin, format!("{HEADER}{KOTLIN_HEADER}\n{kotlin}"));
    let swift = "struct Point: Codable, Equatable, Sendable {\n    let count: Int\n    let distance: Double?\n}\n";
    assert_eq!(models.swift, format!("{HEADER}\n{swift}"));
}

#[test]
fn a_nested_object_comes_before_its_parent_and_a_ref_uses_the_selected_name() {
    let parent = object(&[("child", &object(&[("value", STRING)])), ("point?", r#"{"kind": "ref", "name": "point"}"#)]);
    let selection = &[("parent", DEFAULT), ("point", Options { kotlin_name: Some("CustomPoint"), ..DEFAULT })];
    let models = render_all(&format!("\"parent\": {parent}, {POINT}"), selection, &[]).unwrap();
    assert!(models.kotlin.contains("  val child: PrototypeParentChild,\n  val point: CustomPoint? = null,\n"));
    let at = |text: &str| models.kotlin.find(text).unwrap();
    assert!(at("data class PrototypeParentChild(") < at("data class PrototypeParent("));
    assert!(models.swift.contains("let child: ParentChild\n") && models.swift.contains("let point: Point?\n"));
}

#[test]
fn identifiers_are_escaped_only_where_the_language_reserves_them() {
    let declared = |name, language| escape(name, language, Position::Declaration);
    for name in ["when", "typeof"] {
        assert_eq!(declared(name, Kotlin), format!("`{name}`"));
        assert_eq!(declared(name, Swift), name);
    }
    for name in ["switch", "default", "in", "class"] {
        assert_eq!(declared(name, Swift), format!("`{name}`"));
    }
    for name in ["value", "left", "get", "set", "optional", "none", "lazy", "weak", "actor", "async", "some", "any", "open", "package"] {
        assert_eq!(declared(name, Swift), name);
    }
    for (name, member, argument) in [
        ("self", true, false),
        ("Type", true, false),
        ("Protocol", true, false),
        ("init", true, false),
        ("inout", false, true),
        ("var", false, true),
        ("let", false, true),
        ("switch", false, false),
        ("in", false, false),
    ] {
        assert_eq!(escape(name, Swift, Position::Member) != name, member, "{name} after a dot");
        assert_eq!(escape(name, Swift, Position::Argument) != name, argument, "{name} as a label");
    }
}

fn choice() -> String {
    format!("\"choice\": {}", union(&[("switch", &[("in?", STRING)]), ("default", &[("when", BOOLEAN)])]))
}

#[test]
fn a_union_is_a_kotlin_sealed_class_with_names_and_docs() {
    let selection = &[(
        "choice",
        Options {
            kotlin_name: Some("CustomChoice"),
            variant_names: &[("switch", "CustomSwitch")],
            doc: Some("Choice."),
            variant_docs: &[("switch", "Switch.")],
            ..DEFAULT
        },
    )];
    let expected = r#"
/** Choice. */
@Serializable sealed class CustomChoice

/** Switch. */
@SerialName("switch")
@Serializable
data class CustomSwitch(val `in`: String? = null) : CustomChoice()

@SerialName("default")
@Serializable
data class PrototypeDefaultChoice(val `when`: Boolean) : CustomChoice()
"#;
    let models = render_all(&choice(), selection, &[]).unwrap();
    assert_eq!(models.kotlin, kotlin_file(UNION_IMPORTS, &expected[1..]));
}

#[test]
fn a_union_is_a_swift_enum_that_codes_itself() {
    let models = render_all(&choice(), &[("choice", Options { swift_name: Some("ChoiceValue"), ..DEFAULT })], &[]).unwrap();
    let expected = r#"
enum ChoiceValue: Codable, Equatable, Sendable {
    case `switch`(in: String?)
    case `default`(when: Bool)

    private enum CodingKeys: String, CodingKey {
        case type
        case `in`
        case when
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let type = try container.decode(String.self, forKey: .type)
        switch type {
        case "switch":
            self = try .switch(
                in: container.decodeIfPresent(String.self, forKey: .in)
            )
        case "default":
            self = try .default(
                when: container.decode(Bool.self, forKey: .when)
            )
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type,
                in: container,
                debugDescription: "Unknown ChoiceValue type \(type)"
            )
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .switch(in: `in`):
            try container.encode("switch", forKey: .type)
            try container.encodeIfPresent(`in`, forKey: .in)
        case let .default(when: when):
            try container.encode("default", forKey: .type)
            try container.encode(when, forKey: .when)
        }
    }
}
"#;
    assert_eq!(models.swift, format!("{HEADER}{expected}"));
}

#[test]
fn a_union_codes_only_what_it_conforms_to() {
    let swift = |conformances| {
        let selection = &[("choice", Options { swift_conformances: conformances, ..DEFAULT })];
        render_all(&choice(), selection, &[]).unwrap().swift
    };
    let decodes = swift(&["Decodable"]);
    assert!(decodes.contains("enum Choice: Decodable {") && decodes.contains("init(from") && !decodes.contains("func encode"));
    let encodes = swift(&["Encodable"]);
    assert!(encodes.contains("func encode") && !encodes.contains("init(from"));
    assert!(!swift(&["Equatable"]).contains("CodingKeys"));
    assert!(swift(&[]).contains("enum Choice {"));
}

#[test]
fn a_variant_without_fields_is_a_data_object_wrapped_past_100_columns() {
    let models = sample(&union(&[("dismiss", &[])]), KOTLIN_ONLY).unwrap();
    let expected = "@Serializable sealed class PrototypeSample\n\n\
        @SerialName(\"dismiss\") @Serializable data object PrototypeDismissSample : PrototypeSample()\n";
    assert_eq!(models.kotlin, kotlin_file(UNION_IMPORTS, expected));

    let models = sample(&union(&[("hideTheKeyboard", &[])]), KOTLIN_ONLY).unwrap();
    let expected = "\n@SerialName(\"hideTheKeyboard\")\n@Serializable\ndata object PrototypeHideTheKeyboardSample : PrototypeSample()\n";
    assert!(models.kotlin.contains(expected), "{}", models.kotlin);

    let swift = Options { languages: SWIFT, ..DEFAULT };
    refused(sample(&union(&[("dismiss", &[])]), swift), "Definition sample.dismiss: variant without fields is unsupported");
}

#[test]
fn the_tag_is_found_by_its_shape_and_must_be_type_in_kotlin() {
    let kind = |name: &str, tag: &str| object(&[(tag, &format!(r#"{{"kind": "enum", "values": ["{name}"]}}"#)), ("value", STRING)]);
    let tagged = |variants: &[(&str, String)]| {
        let variants: Vec<String> = variants.iter().map(|(name, rule)| format!("\"{name}\": {rule}")).collect();
        format!("{{\"kind\": \"tagged\", \"variants\": {{{}}}}}", variants.join(", "))
    };
    let mixed = tagged(&[("a", kind("a", "type")), ("b", kind("b", "kind"))]);
    refused(sample(&mixed, DEFAULT), "Definition sample: tagged union has no consistent tag field");
    let by_kind = tagged(&[("a", kind("a", "kind"))]);
    refused(sample(&by_kind, DEFAULT), "requires tag field \"type\" to match classDiscriminator; found \"kind\"");
    assert!(sample(&by_kind, Options { languages: SWIFT, ..DEFAULT }).unwrap().swift.contains("forKey: .kind)"));
    refused(sample(&tagged(&[]), DEFAULT), "Definition sample: unsupported kind tagged; missing variants");
}

#[test]
fn a_ref_resolves_to_a_model_then_a_string_enum_then_a_native_type() {
    let holder = object(&[
        ("selected", r#"{"kind": "ref", "name": "point"}"#),
        ("enum", r#"{"kind": "ref", "name": "stringEnum"}"#),
        ("external", r#"{"kind": "array", "item": {"kind": "ref", "name": "external"}}"#),
        ("opaque", r#"{"kind": "ref", "name": "opaque"}"#),
    ]);
    let definitions = format!(r#""holder": {holder}, "stringEnum": {{"kind": "enum", "values": ["a"]}}, {POINT}"#);
    let refs: TypedEntries =
        &[("point", Kotlin, "Wrong"), ("stringEnum", Kotlin, "Wrong"), ("external", Kotlin, "External"), ("opaque", Kotlin, "JsonObject")];
    let renamed = Options { kotlin_name: Some("Renamed"), ..DEFAULT };
    let models = render_all(&definitions, &[("holder", KOTLIN_ONLY), ("point", renamed)], refs).unwrap();
    let fields = "  val selected: Renamed,\n  val enum: String,\n  val external: List<External>,\n  val opaque: JsonObject,\n";
    assert!(models.kotlin.contains(fields), "{}", models.kotlin);
    assert!(models.kotlin.contains("import kotlinx.serialization.json.JsonObject\n"));
    let both = &[("holder", DEFAULT), ("point", DEFAULT)];
    refused(render_all(&definitions, both, refs), "Definition holder.external: unsupported kind ref external");
}

#[test]
fn kotlin_models_may_recurse_and_swift_models_may_not() {
    let to = |name: &str| object(&[("child?", &format!(r#"{{"kind": "ref", "name": "{name}"}}"#))]);
    let direct = format!("\"a\": {}", to("a"));
    assert!(render_all(&direct, &[("a", KOTLIN_ONLY)], &[]).unwrap().kotlin.contains("val child: PrototypeA? = null"));
    refused(render_all(&direct, &[("a", DEFAULT)], &[]), "Definition a.child: recursive ref a is unsupported for Swift");
    let mutual = format!("\"a\": {}, \"b\": {}", to("b"), to("a"));
    refused(render_all(&mutual, &[("a", DEFAULT), ("b", DEFAULT)], &[]), "recursive ref");
    // A recursive model that Swift writes by hand is no recursion between the generated ones.
    let behind = format!("\"holder\": {}, \"wrapper\": {}, \"recursive\": {}", to("wrapper"), to("recursive"), to("recursive"));
    let selection = &[("holder", DEFAULT), ("wrapper", DEFAULT), ("recursive", KOTLIN_ONLY)];
    let models = render_all(&behind, selection, &[("recursive", Swift, "ExternalRecursive")]).unwrap();
    assert!(models.swift.contains("let child: Wrapper?") && models.swift.contains("let child: ExternalRecursive?"));
    assert!(!models.swift.contains("struct Recursive"));
}

#[test]
fn every_leaf_kind_has_a_type_in_both_languages() {
    let rule = object(&[
        ("name", STRING),
        ("key?", r#"{"kind": "boundKey"}"#),
        ("on", BOOLEAN),
        ("mode?", r#"{"kind": "enum", "values": ["a", "b"]}"#),
        ("tags", r#"{"kind": "array", "item": {"kind": "string"}}"#),
        ("json", r#"{"kind": "json"}"#),
        ("scalar?", r#"{"kind": "scalar"}"#),
        ("values", r#"{"kind": "record", "item": {"kind": "json"}}"#),
        ("counts?", r#"{"kind": "record", "item": {"kind": "number", "integer": true}}"#),
    ]);
    let models = sample(&rule, Options { doc: Some("Mixed."), ..DEFAULT }).unwrap();
    let kotlin = "/** Mixed. */
@Serializable
data class PrototypeSample(
  val name: String,
  val key: String? = null,
  val on: Boolean,
  val mode: String? = null,
  val tags: List<String>,
  val json: JsonElement,
  val scalar: PrototypeScalar? = null,
  val values: Map<String, JsonElement>,
  val counts: Map<String, Int>? = null,
)
";
    assert_eq!(models.kotlin, kotlin_file(&format!("{SERIALIZABLE}import kotlinx.serialization.json.JsonElement\n"), kotlin));
    let swift = "
/// Mixed.
struct Sample: Codable, Equatable, Sendable {
    let name: String
    let key: String?
    let on: Bool
    let mode: String?
    let tags: [String]
    let json: JSONValue
    let scalar: JSONValue?
    let values: [String: JSONValue]
    let counts: [String: Int]?
}
";
    assert_eq!(models.swift, format!("{HEADER}{swift}"));
    let scalar = sample(&object(&[("value", r#"{"kind": "scalar"}"#)]), DEFAULT).unwrap();
    assert!(!scalar.kotlin.contains("import kotlinx.serialization.json"));
}

#[test]
fn a_model_is_emitted_only_in_its_languages() {
    let kotlin_only = render_all(POINT, &[("point", KOTLIN_ONLY)], &[]).unwrap();
    assert!(kotlin_only.kotlin.contains("data class PrototypePoint("));
    assert_eq!(kotlin_only.swift, HEADER);
    let swift_only = Options { languages: SWIFT, swift_name: Some("PrototypePoint"), ..DEFAULT };
    let models = render_all(POINT, &[("point", swift_only)], &[]).unwrap();
    assert_eq!(models.kotlin, format!("{HEADER}{KOTLIN_HEADER}"));
    assert!(models.swift.contains("struct PrototypePoint: Codable"));
    // A union only Swift gets needs no Kotlin import.
    let union_in_swift = render_all(&choice(), &[("choice", Options { languages: SWIFT, ..DEFAULT })], &[]).unwrap();
    assert_eq!(union_in_swift.kotlin, format!("{HEADER}{KOTLIN_HEADER}"));
}

#[test]
fn an_unsupported_rule_is_refused_by_definition_and_field() {
    for kind in ["ref", "color", "choice", "tagged", "record", "map", "screenMap", "data", "true", "array"] {
        let rule = object(&[("value", &format!(r#"{{"kind": "{kind}"}}"#))]);
        refused(sample(&rule, DEFAULT), &format!("Definition sample.value: unsupported kind {kind}"));
    }
    for (rule, kind) in [
        (r#"{"kind": "enum", "values": [true, false]}"#, "enum"),
        (r#"{"kind": "array", "item": {"kind": "ref", "name": "x"}}"#, "ref x"),
        (r#"{"kind": "array", "item": {"kind": "array"}}"#, "array"),
        (r#"{"kind": "record", "item": {"kind": "choice"}}"#, "choice"),
    ] {
        refused(sample(&object(&[("value", rule)]), DEFAULT), &format!("Definition sample.value: unsupported kind {kind}"));
    }
    let variant = union(&[("future", &[("added", CHOICE)])]);
    refused(sample(&variant, KOTLIN_ONLY), "Definition future.added: unsupported kind choice");
    refused(sample(STRING, DEFAULT), "Definition sample: unsupported kind string; expected object or tagged");
    refused(sample(&object(&[]), DEFAULT), "Definition sample: empty objects are unsupported");
    refused(render_all(POINT, &[("absent", DEFAULT)], &[]), "Definition absent: not found");
}

#[test]
fn a_native_type_replaces_a_rule_that_maps_to_nothing() {
    let rule = object(&[("value?", CHOICE), ("screens", r#"{"kind": "screenMap"}"#)]);
    let field_types = &[
        ("value", Kotlin, "NativeValue"),
        ("value", Swift, "OtherValue"),
        ("screens", Kotlin, "Map<String, JsonArray>"),
        ("screens", Swift, "OtherScreens"),
    ];
    let models = sample(&rule, Options { field_types, ..DEFAULT }).unwrap();
    assert!(models.kotlin.contains("  val value: NativeValue? = null,\n  val screens: Map<String, JsonArray>,\n"));
    assert!(models.kotlin.contains("import kotlinx.serialization.json.JsonArray\n"));
    assert!(models.swift.contains("    let value: OtherValue?\n    let screens: OtherScreens\n"));
    let kotlin_types = &[("value", Kotlin, "NativeValue"), ("screens", Kotlin, "NativeScreens")];
    refused(sample(&rule, Options { field_types: kotlin_types, ..DEFAULT }), "unsupported kind choice");
}

#[test]
fn an_object_has_field_docs_defaults_and_validators() {
    let rule = object(&[("variant?", STRING), ("value", r#"{"kind": "number", "integer": true}"#)]);
    let options = Options {
        field_docs: &[("variant", "First line.\nSecond line."), ("value", "Value.")],
        field_defaults: &[("variant", Kotlin, "\"filled\"")],
        validators: &[
            ("variant", Kotlin, "validateVariant"),
            ("variant", Swift, "validateVariant"),
            ("value", Kotlin, "validateValue"),
            ("value", Swift, "validateValue"),
        ],
        swift_conformances: &["Decodable", "Equatable"],
        ..DEFAULT
    };
    let models = sample(&rule, options).unwrap();
    let kotlin = r#"@Serializable
data class PrototypeSample(
  /**
   * First line.
   * Second line.
   */
  val variant: String = "filled",
  /** Value. */
  val value: Int,
) {
  init {
    validateVariant(variant)
    validateValue(value)
  }
}
"#;
    assert_eq!(models.kotlin, kotlin_file(SERIALIZABLE, kotlin));
    let swift = "
struct Sample: Decodable, Equatable {
    /// First line.
    /// Second line.
    let variant: String?
    /// Value.
    let value: Int

    private enum CodingKeys: String, CodingKey {
        case variant
        case value
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let variant = try container.decodeIfPresent(String.self, forKey: .variant)
        try validateVariant(variant, forKey: .variant, in: container)
        let value = try container.decode(Int.self, forKey: .value)
        try validateValue(value, forKey: .value, in: container)
        self.variant = variant
        self.value = value
    }
}
";
    assert_eq!(models.swift, format!("{HEADER}{swift}"));
}

#[test]
fn a_default_or_validator_that_could_not_work_is_refused() {
    let optional = object(&[("value?", STRING)]);
    let defaults = |field_defaults| Options { field_defaults, ..DEFAULT };
    refused(sample(&optional, defaults(&[("value", Swift, "\"x\"")])), "Definition sample.value: Swift field defaults are unsupported");
    refused(sample(&optional, defaults(&[("value", Kotlin, "null")])), "a non-null value");
    refused(sample(&object(&[("value", STRING)]), defaults(&[("value", Kotlin, "\"x\"")])), "defaults require an optional field");
    let options = Options { swift_conformances: &["Encodable"], validators: &[("value", Swift, "check")], ..DEFAULT };
    refused(sample(&optional, options), "Definition sample: Swift validators require a Decodable conformance");
    refused(sample(&union(&[("a", &[("value?", STRING)])]), options), "Swift validators require a Decodable conformance");
}

#[test]
fn kotlin_fields_can_be_left_out_and_reordered() {
    let rule = object(&[("added", STRING), ("ios", CHOICE), ("second", STRING), ("first", STRING), ("later", STRING)]);
    let options = Options { languages: KOTLIN, omit_kotlin_fields: &["ios"], kotlin_field_order: &["first", "second"], ..DEFAULT };
    let kotlin = sample(&rule, options).unwrap().kotlin;
    assert!(kotlin.contains("(\n  val first: String,\n  val second: String,\n  val added: String,\n  val later: String,\n)"), "{kotlin}");
}

#[test]
fn a_string_constructor_wraps_a_mode_value() {
    let mode = r#"{"kind": "ref", "name": "colorValue"}"#;
    let number = r#"{"kind": "number"}"#;
    let definitions = format!(
        "\"border\": {}, \"stop\": {}",
        object(&[("width", number), ("color", mode)]),
        object(&[("color", mode), ("position?", number)])
    );
    let color = Options { languages: KOTLIN, kotlin_string_overloads: &["color"], ..DEFAULT };
    let selection = &[("border", color), ("stop", color)];
    let models = render_all(&definitions, selection, &[("colorValue", Kotlin, "PrototypeModeValue")]).unwrap();
    let expected = "@Serializable
data class PrototypeBorder(
  val width: Double,
  val color: PrototypeModeValue,
) {
  constructor(width: Double, color: String) : this(width, PrototypeModeValue.Single(color))
}

@Serializable
data class PrototypeStop(
  val color: PrototypeModeValue,
  val position: Double? = null,
) {
  constructor(
    color: String,
    position: Double? = null,
  ) : this(PrototypeModeValue.Single(color), position)
}
";
    assert_eq!(models.kotlin, kotlin_file(SERIALIZABLE, expected));
    refused(sample(&object(&[("color", STRING)]), color), "requires a PrototypeModeValue field");
    refused(sample(&object(&[("image", STRING)]), color), "requires a PrototypeModeValue field");
}

#[test]
fn a_variant_key_wins_over_a_field_key_in_its_language() {
    let options = Options {
        field_types: &[("value", Kotlin, "String"), ("value", Swift, "String"), ("one.value", Kotlin, "Int")],
        field_docs: &[("value", "Shared."), ("one.value", "One.")],
        field_defaults: &[("value", Kotlin, "\"fallback\""), ("one.value", Kotlin, "1")],
        validators: &[
            ("value", Kotlin, "checkShared"),
            ("value", Swift, "checkShared"),
            ("one.value", Kotlin, "checkOne"),
            ("one.value", Swift, "checkOne"),
        ],
        swift_conformances: &["Decodable"],
        ..DEFAULT
    };
    let models = sample(&union(&[("one", &[("value?", CHOICE)]), ("two", &[("value?", CHOICE)])]), options).unwrap();
    let kotlin = r#"@Serializable sealed class PrototypeSample

@SerialName("one")
@Serializable
data class PrototypeOneSample(
  /** One. */
  val value: Int = 1,
) : PrototypeSample() {
  init {
    checkOne(value)
  }
}

@SerialName("two")
@Serializable
data class PrototypeTwoSample(
  /** Shared. */
  val value: String = "fallback",
) : PrototypeSample() {
  init {
    checkShared(value)
  }
}
"#;
    assert_eq!(models.kotlin, kotlin_file(UNION_IMPORTS, kotlin));
    for text in [
        "    /// One.\n    case one(value: String?)\n    /// Shared.\n    case two(value: String?)\n",
        "        case \"one\":\n            let value = try container.decodeIfPresent(String.self, forKey: .value)\n            \
         try checkOne(value, forKey: .value, in: container)\n            self = .one(\n                value: value\n            )\n",
        "            try checkShared(value, forKey: .value, in: container)\n",
    ] {
        assert!(models.swift.contains(text), "{}", models.swift);
    }
}

fn base_union() -> String {
    union(&[("first", &[("own", BOOLEAN), ("id?", STRING), ("tap?", STRING)]), ("second", &[("id", STRING)])])
}

#[test]
fn shared_fields_are_properties_of_the_sealed_class() {
    let options = Options {
        kotlin_base_fields: &["id", "tap"],
        kotlin_base_docs: &[("id", "Identity."), ("tap", "Optional gesture.")],
        ..KOTLIN_ONLY
    };
    let expected = r#"@Serializable
sealed class PrototypeSample {
  /** Identity. */
  abstract val id: String?
  /** Optional gesture. */
  open val tap: String?
    get() = null
}

@SerialName("first")
@Serializable
data class PrototypeFirstSample(
  override val id: String? = null,
  override val tap: String? = null,
  val own: Boolean,
) : PrototypeSample()

@SerialName("second")
@Serializable
data class PrototypeSecondSample(override val id: String) : PrototypeSample()
"#;
    assert_eq!(sample(&base_union(), options).unwrap().kotlin, kotlin_file(UNION_IMPORTS, expected));
    // A variant written by hand still counts for the base.
    let by_hand = Options { kotlin_hand_written_variants: &["first"], ..options };
    let kotlin = sample(&base_union(), by_hand).unwrap().kotlin;
    assert!(kotlin.contains("open val tap: String?") && !kotlin.contains("PrototypeFirstSample"));
}

#[test]
fn a_shared_field_must_exist_and_have_one_type() {
    let base = |kotlin_base_fields, field_types| Options { kotlin_base_fields, field_types, ..KOTLIN_ONLY };
    refused(sample(&base_union(), base(&["missing"], &[])), "Kotlin base PrototypeSample: unknown field missing");
    refused(sample(&base_union(), base(&["id"], &[("second.id", Kotlin, "Int")])), "types differ between variants");
}
