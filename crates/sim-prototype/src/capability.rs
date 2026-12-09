//! Capability gates: which renderer capabilities a spec needs, so a renderer that does not
//! advertise one refuses the spec with a precise message instead of drawing it wrong.
//!
//! A gate names a capability and finds the authored fields that need it. The table here holds
//! the gates ported so far; `required_capabilities` and the `supported_capabilities` option
//! work for any gate added to it.

use serde_json::{Map, Value};
use std::collections::BTreeSet;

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
    pub fields: fn(&Value, Option<Renderer>) -> Vec<String>,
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

fn nodes(spec: &Value) -> Vec<(&Map<String, Value>, String)> {
    crate::semantic::walk_nodes(spec)
}

const GLASS_NAMESPACE_FIELDS: [&str; 4] = ["glassGroup", "glassUnion", "glassTransition", "backgroundExtension"];

/// Authored styles, including conditional styles: `surface` and `glass`, and iOS glass namespaces.
fn glass_fields(spec: &Value, renderer: Option<Renderer>) -> Vec<String> {
    let mut paths = Vec::new();
    for (node, path) in nodes(spec) {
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

fn scroll_edge_fields(spec: &Value, _: Option<Renderer>) -> Vec<String> {
    nodes(spec)
        .into_iter()
        .filter(|(node, _)| node.get("type").and_then(Value::as_str) == Some("scroll") && node.contains_key("edgeEffect"))
        .map(|(_, path)| format!("{path}.edgeEffect"))
        .collect()
}

fn links_fields(spec: &Value, _: Option<Renderer>) -> Vec<String> {
    if spec.get("links").is_some() { vec!["links".into()] } else { Vec::new() }
}

fn design_platform_fields(spec: &Value, _: Option<Renderer>) -> Vec<String> {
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
    Gate { capability: "prototype_links_v1", fields: links_fields, message: |fields, _| plain_message("prototype_links_v1", fields) },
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
];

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

/// Every capability a spec needs: the gate table's, then the declared ones the table did not name.
pub fn required_capabilities(spec: &Value, renderer: Option<Renderer>) -> Vec<Required> {
    let mut required: Vec<Required> = GATES
        .iter()
        .filter_map(|gate| {
            let fields = (gate.fields)(spec, renderer);
            (!fields.is_empty()).then(|| Required {
                capability: gate.capability.to_owned(),
                message: (gate.message)(&fields, renderer),
                fields,
            })
        })
        .collect();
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
    let names: BTreeSet<String> =
        GATES.iter().filter(|gate| !(gate.fields)(spec, renderer).is_empty()).map(|gate| gate.capability.to_owned()).collect();
    names.into_iter().collect()
}

/// The error for a renderer that lacks capabilities the spec needs, naming them in order.
pub(crate) fn unsupported_error(spec: &Value, supported: &BTreeSet<String>) -> Option<String> {
    let mut missing: Vec<String> = Vec::new();
    for gate in GATES.iter().filter(|g| !(g.fields)(spec, None).is_empty()) {
        if !supported.contains(gate.capability) && !missing.iter().any(|m| m == gate.capability) {
            missing.push(gate.capability.to_owned());
        }
    }
    for capability in declared_capabilities(spec) {
        if !supported.contains(&capability) && !missing.contains(&capability) {
            missing.push(capability);
        }
    }
    (!missing.is_empty()).then(|| format!("Unsupported capabilities: {}", missing.join(", ")))
}
