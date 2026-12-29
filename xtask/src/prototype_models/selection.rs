//! Which contract definitions become Kotlin and Swift models, under which names, and what the
//! contract can't say about them: docs, native types, defaults and constructor order.

use super::node_action::{ACTION, NODE};
use Language::{Kotlin, Swift};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Kotlin,
    Swift,
}

pub const KOTLIN: &[Language] = &[Kotlin];
#[cfg(test)]
pub const SWIFT: &[Language] = &[Swift];

/// `(key, language, text)` rows. A field key is `field` or `variant.field`; the longer one wins.
pub type TypedEntries = &'static [(&'static str, Language, &'static str)];
/// `(key, text)` rows.
pub type Entries = &'static [(&'static str, &'static str)];
/// The definitions to emit, in output order.
pub type Selection<'a> = &'a [(&'static str, Options)];

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The languages the definition is emitted in, so a model has no copy nobody reads.
    pub languages: &'static [Language],
    /// `Prototype<Name>` when absent.
    pub kotlin_name: Option<&'static str>,
    /// `<Name>` when absent.
    pub swift_name: Option<&'static str>,
    pub swift_conformances: &'static [&'static str],
    /// Kotlin class names of a union's variants; `Prototype<Variant><Union>` when absent.
    pub variant_names: Entries,
    pub variant_docs: Entries,
    pub doc: Option<&'static str>,
    /// Types used as written, instead of what the field's rule maps to.
    pub field_types: TypedEntries,
    pub field_docs: Entries,
    /// Fields the Kotlin model leaves out: the contract validates them and they are stripped before decoding.
    pub omit_kotlin_fields: &'static [&'static str],
    /// Kotlin constructor parameters in order; fields it doesn't name follow in contract order.
    pub kotlin_field_order: &'static [&'static str],
    /// Non-null defaults of optional fields. Kotlin only.
    pub field_defaults: TypedEntries,
    /// Union fields the Kotlin sealed class declares, in order. Empty for a plain sealed class.
    pub kotlin_base_fields: &'static [&'static str],
    pub kotlin_base_docs: Entries,
    /// `PrototypeModeValue` fields that get a second constructor taking a `String`.
    pub kotlin_string_overloads: &'static [&'static str],
    /// Variants written by hand, whose fields still count for the Kotlin base.
    pub kotlin_hand_written_variants: &'static [&'static str],
    /// Functions called with a field's value when a model is built (Kotlin) or decoded (Swift).
    pub validators: TypedEntries,
}

pub const DEFAULT: Options = Options {
    languages: &[Kotlin, Swift],
    kotlin_name: None,
    swift_name: None,
    swift_conformances: &["Codable", "Equatable", "Sendable"],
    variant_names: &[],
    variant_docs: &[],
    doc: None,
    field_types: &[],
    field_docs: &[],
    omit_kotlin_fields: &[],
    kotlin_field_order: &[],
    field_defaults: &[],
    kotlin_base_fields: &[],
    kotlin_base_docs: &[],
    kotlin_string_overloads: &[],
    kotlin_hand_written_variants: &[],
    validators: &[],
};

/// The contract objects and tagged unions emitted as models.
pub const MODELS: Selection<'static> = &[
    (
        "dataWhere",
        Options {
            swift_name: Some("PrototypeDataWhere"),
            swift_conformances: &["Decodable", "Equatable", "Sendable"],
            field_types: &[("equals", Kotlin, "EmitContextBinding"), ("equals", Swift, "JSONValue")],
            ..DEFAULT
        },
    ),
    ("requestUploadFile", DEFAULT),
    ("requestUploadPart", DEFAULT),
    ("channel", Options { languages: KOTLIN, field_types: &[("headers", Kotlin, "Map<String, JsonElement>")], ..DEFAULT }),
    ("channelReconnect", Options { languages: KOTLIN, ..DEFAULT }),
    ("channelRoute", Options { languages: KOTLIN, field_types: &[("when", Kotlin, "JsonElement")], ..DEFAULT }),
    ("iconEffectTrigger", DEFAULT),
    ("iconEffect", DEFAULT),
    ("loop", Options { languages: KOTLIN, ..DEFAULT }),
    ("press", Options { swift_name: Some("PrototypePress"), swift_conformances: &["Decodable", "Equatable", "Sendable"], ..DEFAULT }),
    ("shared", Options { swift_conformances: &["Decodable", "Equatable", "Sendable"], ..DEFAULT }),
    ("shadow", Options { swift_conformances: &["Decodable", "Equatable", "Sendable"], ..DEFAULT }),
    ("fadeEdges", DEFAULT),
    (
        "glass",
        Options { swift_name: Some("PrototypeGlassOptions"), swift_conformances: &["Decodable", "Equatable", "Sendable"], ..DEFAULT },
    ),
    ("glassGroup", DEFAULT),
    ("backdrop", Options { languages: KOTLIN, ..DEFAULT }),
    ("semantics", Options { languages: KOTLIN, ..DEFAULT }),
    ("imageFilter", Options { swift_conformances: &["Decodable", "Equatable", "Sendable"], ..DEFAULT }),
    (
        "tooltipSpotlight",
        Options { doc: Some("Tooltip spotlight hole: padding 0..64 dp (default 8), cornerRadius 0..64 dp (default 12)."), ..DEFAULT },
    ),
    ("action", ACTION),
    ("node", NODE),
    ("routeEntry", Options { languages: KOTLIN, ..DEFAULT }),
    ("route", Options { languages: KOTLIN, ..DEFAULT }),
    (
        "swipeAction",
        Options {
            languages: KOTLIN,
            doc: Some(
                "One swipe-revealed button: [label] is its text and accessibility name, [role] `destructive`\n\
                selects error colours, [color] (hex or theme role) overrides the background.",
            ),
            ..DEFAULT
        },
    ),
    (
        "swipeActions",
        Options {
            languages: KOTLIN,
            doc: Some("A right swipe reveals `start`, a left swipe `end`; [fullSwipe] runs the first entry."),
            ..DEFAULT
        },
    ),
    ("textSpan", Options { languages: KOTLIN, ..DEFAULT }),
    (
        "textSpanStyle",
        Options {
            languages: KOTLIN,
            field_types: &[("fontFamily", Kotlin, "PrototypeFontFamily")],
            // The Kotlin model has no field for a span's stagger.
            omit_kotlin_fields: &["stagger"],
            ..DEFAULT
        },
    ),
    (
        "linkify",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypeLinkifyOptions"),
            field_types: &[("onTap", Kotlin, "JsonArray")],
            doc: Some(
                "`linkify` on a text node: the [kinds] to detect, the [style] of a match and the actions a tap\n\
                runs. [onTap] stays JSON because its `{match}` bindings are bound per match before decoding\n\
                ([PrototypeLinkify.actions]).",
            ),
            ..DEFAULT
        },
    ),
    (
        "chartSeries",
        Options {
            languages: KOTLIN,
            doc: Some("One chart series: the `/data` array at [path], its points' [y] and optional [x] members."),
            ..DEFAULT
        },
    ),
    // `themeColors` stays hand-written: its constructor puts light and dark after the color roles.
    (
        "themeTypography",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypeSpecThemeTypography"),
            doc: Some("`scale` multiplies every Material type role; `fontFamily` is sans, serif or mono."),
            ..DEFAULT
        },
    ),
    (
        "themeShapes",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypeSpecThemeShapes"),
            doc: Some("`corner` picks one of the Material corner families (none, small, medium, large, full)."),
            ..DEFAULT
        },
    ),
    (
        "theme",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypeSpecTheme"),
            field_types: &[("colors", Kotlin, "PrototypeSpecThemeColors")],
            omit_kotlin_fields: &["ios", "android"],
            ..DEFAULT
        },
    ),
    ("platformHandlers", Options { languages: KOTLIN, doc: Some("Root `platform`: action lists keyed by `<module>.<event>`."), ..DEFAULT }),
    (
        "platformRequires",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypeRequires"),
            // An empty list means "none declared"; `PrototypeRequiresSerializer` leaves it out on encode.
            field_defaults: &[("capabilities", Kotlin, "emptyList()")],
            doc: Some(
                "The root `requires` block (#14294): platform modules, permissions, background needs and explicit\n\
                capabilities.",
            ),
            ..DEFAULT
        },
    ),
    (
        "platformPermission",
        Options {
            languages: KOTLIN,
            kotlin_name: Some("PrototypePermissionRequirement"),
            doc: Some("One declared permission: a canonical [name] and the [purpose] shown to the user."),
            ..DEFAULT
        },
    ),
    ("scrollEdge", DEFAULT),
    ("scrollTransition", DEFAULT),
    ("scrollLinked", DEFAULT),
    (
        "iosPresentationNamespace",
        Options { field_types: &[("backgroundExtension", Kotlin, "Boolean"), ("backgroundExtension", Swift, "Bool")], ..DEFAULT },
    ),
    (
        "iosNamespace",
        Options {
            swift_conformances: &["Decodable"],
            field_types: &[
                ("bottomAccessory", Swift, "PrototypeNode"),
                ("backgroundExtension", Kotlin, "Boolean"),
                ("backgroundExtension", Swift, "Bool"),
            ],
            ..DEFAULT
        },
    ),
    ("androidNamespace", DEFAULT),
    ("offset", DEFAULT),
    ("padding", DEFAULT),
    ("bounds", Options { languages: KOTLIN, ..DEFAULT }),
    ("sheetCondition", Options { languages: KOTLIN, ..DEFAULT }),
    ("safeAreaPadding", DEFAULT),
    ("animate", Options { doc: Some("A node's style animation: mutually exclusive `tempo` or `durationMs`/`easing`."), ..DEFAULT }),
    (
        "stagger",
        Options {
            languages: KOTLIN,
            doc: Some("Container `stagger` (#15247): each `visibleWhen` child enters `ms` after the previous one."),
            ..DEFAULT
        },
    ),
    (
        "zoomable",
        Options {
            swift_name: Some("PrototypeImageZoomable"),
            swift_conformances: &["Decodable"],
            doc: Some("An image's zoom range: 1 up to `maxScale` (1..8)."),
            ..DEFAULT
        },
    ),
    ("radioOption", DEFAULT),
    (
        "buttonSplit",
        Options { languages: KOTLIN, doc: Some("An M3 Expressive split `button`: its trailing half opens [menu]."), ..DEFAULT },
    ),
    ("fabMenuItem", Options { languages: KOTLIN, ..DEFAULT }),
    (
        "fabMenu",
        Options { languages: KOTLIN, doc: Some("An M3 Expressive FAB menu: tapping the `fab` toggles 2..6 [items] above it."), ..DEFAULT },
    ),
    (
        "chartRange",
        Options { swift_name: Some("PrototypeChartRange"), doc: Some("A fixed y axis for a chart; `max` is above `min`."), ..DEFAULT },
    ),
    ("container", Options { languages: KOTLIN, ..DEFAULT }),
    ("selector", Options { languages: KOTLIN, ..DEFAULT }),
    ("shader", Options { kotlin_name: Some("PrototypeShader"), swift_name: Some("PrototypeShader"), ..DEFAULT }),
    ("styleWhenEntry", Options { languages: KOTLIN, kotlin_name: Some("PrototypeStyleWhen"), ..DEFAULT }),
    (
        "appBarAction",
        Options {
            swift_name: Some("PrototypeAppBarAction"),
            swift_conformances: &["Decodable"],
            doc: Some("An icon-only control in a `topAppBar`: the icon, its accessible label and its tap."),
            ..DEFAULT
        },
    ),
    (
        "dialogButton",
        Options {
            swift_name: Some("PrototypeDialogButton"),
            swift_conformances: &["Decodable"],
            doc: Some("A `dialog` or `snackbar` button: a tap closes its container, then runs `onTap`."),
            ..DEFAULT
        },
    ),
    (
        "scrollRefresh",
        Options {
            languages: KOTLIN,
            doc: Some(
                "Pull-to-refresh on a vertical [PrototypeScrollNode]: the indicator shows while the boolean state\n\
                [stateKey] is true. A pull writes true to it and runs [onRefresh]; the prototype or a patch\n\
                writes false to end it.",
            ),
            ..DEFAULT
        },
    ),
    (
        "anchor",
        Options {
            languages: KOTLIN,
            variant_docs: &[(
                "bounds",
                "Screen-space dp [bounds]. [alignment] (`cover` when absent) lays the node over them or along one\n\
                of their edges, then [offset] shifts it. The host resolves an element anchor into this shape, so\n\
                it is the only anchor the renderer lays out (#9316).",
            )],
            ..DEFAULT
        },
    ),
    ("placement", Options { swift_conformances: &["Decodable"], ..DEFAULT }),
    (
        "window",
        Options {
            languages: KOTLIN,
            omit_kotlin_fields: &["ios", "android"],
            kotlin_field_order: &[
                "placement",
                "opacity",
                "layer",
                "persistence",
                "chrome",
                "deadTaps",
                "backdrop",
                "transition",
                "keepScreenOn",
                "layoutDirection",
                "brightness",
                "orientation",
                "statusBar",
            ],
            field_types: &[("brightness", Kotlin, "JsonElement")],
            field_defaults: &[("opacity", Kotlin, "100")],
            field_docs: &[
                (
                    "layer",
                    "`system` (default when absent) stacks above system UI as an accessibility overlay; `app` stacks\n\
                    just above apps, below the shade, keyboard and screenshot preview, and needs\n\
                    SYSTEM_ALERT_WINDOW.",
                ),
                (
                    "persistence",
                    "`session` (default when absent) ends the prototype with its host session; `device` keeps it\n\
                    interactive after the last client disconnects and disables the idle timeout.",
                ),
                ("chrome", "Fullscreen host chrome: `none` by default, or `bar`; device persistence defaults to `bar`."),
                ("deadTaps", "Opt-in window-local dead-tap events; coordinates never include field contents."),
                ("backdrop", "Blur or tonal fill behind the window (`prototype_backdrop_v1`, #15126)."),
                ("keepScreenOn", "Overlay-scoped window controls (`prototype_platform_window_controls_v1`, #14320)."),
                ("layoutDirection", "Protocol parity only; Android does not advertise or apply layout direction."),
                ("brightness", "`\"system\"` or a whole 0-100 brightness."),
            ],
            ..DEFAULT
        },
    ),
    (
        "gradient",
        Options {
            swift_name: Some("PrototypeGradient"),
            swift_conformances: &["Decodable", "Equatable"],
            validators: &[("stops", Swift, "PrototypeGradient.validateStops")],
            ..DEFAULT
        },
    ),
    (
        "listItemTrailing",
        Options {
            swift_name: Some("PrototypeListItemTrailing"),
            variant_names: &[
                ("switch", "PrototypeListItemSwitch"),
                ("checkbox", "PrototypeListItemCheckbox"),
                ("icon", "PrototypeListItemIcon"),
            ],
            doc: Some("The control at the end of a `listItem`: a bound switch or checkbox, or a decorative icon."),
            ..DEFAULT
        },
    ),
    (
        "gradientStop",
        Options {
            kotlin_string_overloads: &["color"],
            swift_name: Some("PrototypeGradientStop"),
            swift_conformances: &["Decodable", "Equatable"],
            doc: Some("One gradient stop: a colour slot and an optional position in 0...1."),
            ..DEFAULT
        },
    ),
    ("border", Options { swift_conformances: &["Decodable"], kotlin_string_overloads: &["color"], ..DEFAULT }),
    (
        "item",
        Options {
            swift_name: Some("NavItem"),
            swift_conformances: &["Decodable"],
            kotlin_string_overloads: &["image"],
            field_docs: &[("image", "An uploaded image asset id, or a `{light, dark}` pair of ids (#11218).")],
            ..DEFAULT
        },
    ),
    // Swift's `Condition` and `Style` have another structure and stay hand-written.
    (
        "condition",
        Options {
            languages: KOTLIN,
            field_types: &[
                ("valid", Kotlin, "PrototypeValidityKeys"),
                ("contains", Kotlin, "PrototypeScalar"),
                ("startsWith", Kotlin, "PrototypeScalar"),
            ],
            field_docs: &[
                ("platform", "A `/platform` pointer (#14294); platform state is device-owned and read-only."),
                ("empty", "With [data]: holds when that value is missing, `[]`, `{}` or `\"\"` (#14207)."),
            ],
            ..DEFAULT
        },
    ),
    (
        "style",
        Options {
            languages: KOTLIN,
            field_types: &[("fontFamily", Kotlin, "PrototypeFontFamily")],
            field_docs: &[
                ("background", "Hex, colour role, or a `{light, dark}` pair of either, as every colour slot (#11218)."),
                ("cornerRadius", "A dp number, a Material Shapes token, or per-corner dp radii."),
                ("shadowColor", "Hex or colour role tinting the `elevation` shadow; absent keeps the platform shadow colour."),
                ("offset", "A dp draw offset; it moves the drawn and touchable node without changing its layout slot."),
                ("pressScale", "Scale (0.5-1) a tappable node shrinks to while pressed; absent leaves it unscaled."),
                ("shimmer", "An animated highlight sweep over a loading placeholder's background (#14207)."),
                ("scale", "A drawn scale (0-4) about the node's centre; absent is 1 (#14208)."),
                ("rotation", "A drawn rotation in degrees (-360..360) about the node's centre (#14208)."),
                ("lineHeight", "Positive sp between baselines."),
                ("letterSpacing", "sp added between letters; negative tightens."),
                ("textDecoration", "`none`, `underline`, `lineThrough` or `underlineLineThrough`."),
                ("fontStyle", "`normal` or `italic`."),
                ("overflow", "How text past `maxLines` or its width ends: `clip` (default), `ellipsis` or `visible`."),
                ("textStyle", "A Material 3 type role (`titleLarge`, ...); explicit size, weight and family still win."),
            ],
            ..DEFAULT
        },
    ),
];

/// The types of definitions that stay hand-written, for the fields that refer to them. A model in
/// [`MODELS`] or a string enum of the same name wins.
pub const TYPE_REFS: TypedEntries = &[
    ("requestUploadValue", Kotlin, "kotlinx.serialization.json.JsonObject"),
    ("requestUploadValue", Swift, "JSONValue"),
    ("routeParams", Kotlin, "Map<String, JsonElement>"),
    ("platformBinding", Kotlin, "JsonElement"),
    ("repeat", Kotlin, "PrototypeRepeat"),
    ("swipeActions", Kotlin, "PrototypeSwipeActions"),
    ("pagerDp", Kotlin, "Double"),
    ("textSpan", Kotlin, "PrototypeTextSpan"),
    ("iconName", Kotlin, "String"),
    ("iconVariant", Kotlin, "String"),
    ("check", Kotlin, "PrototypeCheck"),
    ("menuItem", Kotlin, "PrototypeMenuItem"),
    ("pagerPageSize", Kotlin, "PrototypePagerPageSize"),
    ("detent", Kotlin, "PrototypeDetent"),
    ("chartSeries", Kotlin, "PrototypeChartSeries"),
    // A map's markers and polylines (#14309) stay JSON until a renderer types them.
    ("mapMarkers", Kotlin, "JsonObject"),
    ("mapPolyline", Kotlin, "JsonObject"),
    ("iconEffectRepeat", Kotlin, "PrototypeIconEffectRepeat"),
    ("iconEffectRepeat", Swift, "PrototypeIconEffectRepeat"),
    ("colorValue", Kotlin, "PrototypeModeValue"),
    ("colorValue", Swift, "PrototypeModeValue"),
    ("action", Kotlin, "PrototypeAction"),
    ("action", Swift, "PrototypeAction"),
    ("condition", Kotlin, "PrototypeCondition"),
    ("style", Kotlin, "PrototypeStyle"),
    ("gradientStop", Kotlin, "PrototypeGradientStop"),
    ("gradient", Kotlin, "PrototypeGradient"),
    ("gradient", Swift, "PrototypeGradient"),
    ("dimension", Kotlin, "PrototypeDimension"),
    ("cornerRadius", Kotlin, "PrototypeCornerRadius"),
    ("imageAsset", Kotlin, "PrototypeModeValue"),
    ("imageAsset", Swift, "PrototypeModeValue"),
    ("semantics", Swift, "PrototypeSemantics"),
    ("effect", Kotlin, "JsonObject"),
    ("keyframes", Kotlin, "JsonObject"),
    ("colorToken", Kotlin, "String"),
    ("listRepeat", Kotlin, "PrototypeRepeat"),
];
