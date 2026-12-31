//! Capability gates: which renderer capabilities a spec needs, so a renderer that does not
//! advertise one refuses the spec with a precise message instead of drawing it wrong.
//!
//! A gate names a capability and finds the authored fields that need it. `GATES` is AutoMobile's
//! `PROTOTYPE_SPEC_CAPABILITY_GATES` in its order (the features' own gates live in `gates.rs` and
//! `platform_gates.rs`); `table` appends the platform module gates generated from the contract's
//! `platformModules`, as AutoMobile's `PROTOTYPE_PLATFORM_MODULE_GATES` does.

use crate::accessory::Placed;
use crate::gates as g;
use crate::platform_gates as p;
use crate::tree::Tree;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// The renderer a spec is for, when the caller knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    Android,
    Ios,
}

impl Renderer {
    pub fn name(self) -> &'static str {
        match self {
            Renderer::Android => "android",
            Renderer::Ios => "ios",
        }
    }
}

/// One capability a spec feature needs.
pub struct Gate {
    pub capability: &'static str,
    /// The authored paths of the feature, in tree order; empty when the spec does not use it.
    pub fields: fn(&Tree<'_>, Option<Renderer>) -> Vec<String>,
    /// What to tell the author when the renderer lacks the capability.
    pub message: fn(&[String], Option<Renderer>) -> String,
}

/// A capability a spec needs, with the fields that need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Required {
    pub capability: String,
    pub fields: Vec<String>,
    pub message: String,
}

fn plain_message(capability: &str, fields: &[String]) -> String {
    format!("The device does not advertise {capability}, required by {}. Nothing was shown.", fields.first().map_or("", String::as_str))
}

pub(crate) const GLASS_NAMESPACE_FIELDS: [&str; 4] = ["glassGroup", "glassUnion", "glassTransition", "backgroundExtension"];

/// Authored styles, including conditional styles: `surface` and `glass`, and iOS glass namespaces.
fn glass_fields(spec: &Tree<'_>, renderer: Option<Renderer>) -> Vec<String> {
    let mut paths = Vec::new();
    for (node, path) in spec.nodes() {
        let mut styles = vec![(node.get("style"), format!("{path}.style"))];
        if let Some(Value::Array(entries)) = node.get("styleWhen") {
            styles.extend(entries.iter().enumerate().map(|(i, e)| (e.get("style"), format!("{path}.styleWhen[{i}].style"))));
        }
        for (style, at) in styles {
            for key in ["surface", "glass"] {
                if style.and_then(Value::as_object).is_some_and(|s| s.contains_key(key)) {
                    paths.push(format!("{at}.{key}"));
                }
            }
        }
        if renderer != Some(Renderer::Android) {
            for key in GLASS_NAMESPACE_FIELDS {
                if node.get("ios").and_then(Value::as_object).is_some_and(|ios| ios.contains_key(key)) {
                    paths.push(format!("{path}.ios.{key}"));
                }
            }
        }
    }
    paths
}

fn scroll_edge_fields(spec: &Tree<'_>, _: Option<Renderer>) -> Vec<String> {
    spec.nodes()
        .iter()
        .filter(|(node, _)| node.get("type").and_then(Value::as_str) == Some("scroll") && node.contains_key("edgeEffect"))
        .map(|(_, path)| format!("{path}.edgeEffect"))
        .collect()
}

fn links_fields(spec: &Tree<'_>, _: Option<Renderer>) -> Vec<String> {
    if spec.get("links").is_some() { vec!["links".into()] } else { Vec::new() }
}

fn design_platform_fields(spec: &Tree<'_>, _: Option<Renderer>) -> Vec<String> {
    let platform = spec.get("theme").and_then(|t| t.get("design")).and_then(Value::as_str) == Some("platform");
    if platform { vec!["theme.design".into()] } else { Vec::new() }
}

/// Spec-introduced features must be checked on both show and the complete patch result.
pub const GATES: &[Gate] = &[
    Gate {
        capability: "prototype_glass_v1",
        fields: glass_fields,
        message: |fields, renderer| {
            format!(
                "The device does not advertise prototype_glass_v1, required by {}. Nothing was shown.{}",
                fields.first().map_or("", String::as_str),
                if renderer == Some(Renderer::Android) { " Glass needs an Android renderer with real backdrop blur." } else { "" }
            )
        },
    },
    Gate {
        capability: "prototype_scroll_edge_effect_v1",
        fields: scroll_edge_fields,
        message: |fields, _| plain_message("prototype_scroll_edge_effect_v1", fields),
    },
    g::LOOPS,
    g::MOTION_TOKENS,
    g::CONTENT_TRANSITION,
    Gate { capability: "prototype_links_v1", fields: links_fields, message: |fields, _| plain_message("prototype_links_v1", fields) },
    p::ROUTES,
    g::KEYFRAMES,
    g::CUSTOM_SHADERS,
    Gate {
        capability: "prototype_design_platform_v1",
        fields: design_platform_fields,
        message: |_, renderer| {
            format!(
                "The connected {} renderer does not advertise prototype_design_platform_v1. Update the renderer or use theme.design: \"material\". Nothing was shown.",
                renderer.map_or("", Renderer::name)
            )
        },
    },
    g::ICON_EFFECTS,
    g::MOTION_V3,
    g::STYLE_POLISH_V2,
    g::ADAPTIVE,
    g::DRAWER,
    g::TOOLTIP,
    g::M3_EXPRESSIVE,
    g::STRINGS,
    g::REMOTE_IMAGE,
    g::SEMANTICS,
    g::NESTED_REPEAT,
    g::DERIVE,
    g::DERIVE_FIRST,
    g::FORMAT,
    g::STRING_CONDITIONS,
    g::SCROLL_MOTION,
    g::PLATFORM_NAMESPACE,
    g::THEME_MODES,
    g::DATA_MODEL,
    g::TEXT_FIELD_OPTIONS,
    g::TEXT_FIELD_ACTIONS,
    g::TEXT_FIELD_LEADING_ICON,
    g::FLOW_GRID,
    g::PAGER_STATE_KEY,
    g::BAR_SCROLL,
    g::PAGER_OPTIONS,
    g::GESTURES,
    g::CAROUSEL,
    g::REFRESH,
    g::SWIPE_ACTIONS,
    g::SEARCH_BAR,
    g::BACKDROP,
    g::MEDIA_ITEMS,
    g::LOADING_STATES,
    g::WINDOW_CONTROLS,
    g::LAYOUT_DIRECTION,
    g::HIDE_KEYBOARD,
    g::WINDOW_MOTION,
    g::MOTION_V2,
    g::CHOREOGRAPHY,
    g::EFFECTS,
    g::LAZY_LIST,
    g::CHART,
    g::CHAT_SCROLL,
    g::RICH_TEXT,
    g::LINKIFY,
    g::MENUS,
    g::CONTEXT_MENU,
    p::STACK,
    g::REDUCED_MOTION,
    g::SHARED_ELEMENT_V2,
    g::SHARED_ELEMENT,
    g::STACK_PATTERNS,
    g::STACK_TRANSITIONS,
    g::EMIT_CONTEXT,
    g::CHECKS,
    g::DATA_ACTIONS_V3,
    g::DATA_ACTIONS_V2,
    g::DATA_ACTIONS,
    g::TIMERS,
    g::STORAGE,
    p::NETWORK,
    p::NETWORK_DEVICE,
    p::PLATFORM,
    p::NETWORK_UPLOAD,
];

pub(crate) type Fields = Box<dyn Fn(&Tree<'_>, Option<Renderer>) -> Vec<String> + Send + Sync>;
pub(crate) type Message = Box<dyn Fn(&[String], Option<Renderer>) -> String + Send + Sync>;

/// One gate of the whole table: a `GATES` entry or a generated platform module gate.
pub struct TableGate {
    pub capability: String,
    pub(crate) fields: Fields,
    pub(crate) message: Message,
}

impl TableGate {
    /// The authored paths that need this capability, in tree order.
    pub fn fields(&self, spec: &Value, renderer: Option<Renderer>) -> Vec<String> {
        let placed = crate::accessory::placed(spec);
        self.found(&Tree::new(placed.as_ref().map_or(spec, |p| &p.spec)), placed.as_ref(), renderer)
    }

    /// `fields` over a tree with its accessories placed, told as authored.
    fn found(&self, tree: &Tree<'_>, placed: Option<&Placed>, renderer: Option<Renderer>) -> Vec<String> {
        let fields = (self.fields)(tree, renderer);
        match placed {
            Some(placed) => fields.iter().map(|path| placed.authored(path)).collect(),
            None => fields,
        }
    }
}

/// `GATES`, then one gate per `platformModules` module (its backends and device channels after
/// it), then one per call or event capability.
pub fn table() -> &'static [TableGate] {
    static TABLE: OnceLock<Vec<TableGate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: Vec<TableGate> = GATES
            .iter()
            .map(|gate| {
                let (fields, message) = (gate.fields, gate.message);
                TableGate { capability: gate.capability.to_owned(), fields: Box::new(fields), message: Box::new(message) }
            })
            .collect();
        table.extend(p::module_gates());
        table
    })
}

/// Capabilities a spec declares in `requires`, in either of its two forms.
pub fn declared_capabilities(spec: &Value) -> Vec<String> {
    let requires = spec.get("requires");
    let list = match requires {
        Some(Value::Array(items)) => Some(items),
        Some(Value::Object(map)) => map.get("capabilities").and_then(Value::as_array),
        _ => None,
    };
    list.map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// Real OAuth 2.0 with PKCE, which only a stamped app has (#4094).
pub const OAUTH_CAPABILITY: &str = "prototype_platform_auth_oauth_v1";

/// Whether the spec's `auth` block names a real provider.
pub fn uses_oauth(spec: &Value) -> bool {
    spec["auth"]["provider"] == "oauth"
}

/// Every capability a spec needs: the gate table's, then the declared ones the table did not name.
pub fn required_capabilities(spec: &Value, renderer: Option<Renderer>) -> Vec<Required> {
    let placed = crate::accessory::placed(spec);
    let tree = Tree::new(placed.as_ref().map_or(spec, |p| &p.spec));
    let mut required: Vec<Required> = table()
        .iter()
        .filter_map(|gate| {
            let fields = gate.found(&tree, placed.as_ref(), renderer);
            (!fields.is_empty()).then(|| Required {
                capability: gate.capability.clone(),
                message: (gate.message)(&fields, renderer),
                fields,
            })
        })
        .collect();
    if uses_oauth(spec) {
        required.push(Required {
            message: format!(
                "Real OAuth sign-in works only in an app made with prototype_stamp, which advertises {OAUTH_CAPABILITY}. Nothing was shown."
            ),
            capability: OAUTH_CAPABILITY.into(),
            fields: vec!["auth.provider".into()],
        });
    }
    for capability in declared_capabilities(spec) {
        if !required.iter().any(|r| r.capability == capability) {
            required.push(Required {
                message: format!("The device does not advertise {capability}, required by requires. Nothing was shown."),
                capability,
                fields: vec!["requires".into()],
            });
        }
    }
    required
}

/// Capability names the gate table alone requires, sorted: the set the shared corpus records.
pub fn gate_capabilities(spec: &Value, renderer: Option<Renderer>) -> Vec<String> {
    let placed = crate::accessory::placed(spec);
    let tree = Tree::new(placed.as_ref().map_or(spec, |p| &p.spec));
    let names: BTreeSet<String> =
        table().iter().filter(|gate| !(gate.fields)(&tree, renderer).is_empty()).map(|gate| gate.capability.clone()).collect();
    names.into_iter().collect()
}

/// The error for a renderer that lacks capabilities the spec needs (`unsupportedCapabilitiesError`
/// with the gate capabilities, as AutoMobile's corpus computes them): the gate table's, sorted,
/// then the declared ones, each named once.
pub(crate) fn unsupported_error(spec: &Value, supported: &BTreeSet<String>) -> Option<String> {
    let mut missing: Vec<String> = Vec::new();
    let oauth = uses_oauth(spec).then(|| OAUTH_CAPABILITY.to_owned());
    for capability in gate_capabilities(spec, None).into_iter().chain(oauth).chain(declared_capabilities(spec)) {
        if !supported.contains(&capability) && !missing.contains(&capability) {
            missing.push(capability);
        }
    }
    (!missing.is_empty()).then(|| format!("Unsupported capabilities: {}", missing.join(", ")))
}
