//! The capability gates AutoMobile's `PROTOTYPE_SPEC_CAPABILITY_GATES` table holds beyond the
//! first four: each feature's authored fields and its refusal, ported from the AutoMobile module
//! that owns the feature (`prototypeLoops.ts`, `prototypeKeyframes.ts`, ...). `capability.rs`
//! lists them in the table's order.

use crate::capability::{Gate, Renderer};
use crate::fields::fields_of_kind;
use serde_json::{Map, Value};

pub(crate) fn nodes(spec: &Value) -> Vec<(&Map<String, Value>, String)> {
    crate::semantic::walk_nodes(spec)
}

pub(crate) fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

pub(crate) fn is_type(node: &Map<String, Value>, name: &str) -> bool {
    node.get("type").and_then(Value::as_str) == Some(name)
}

pub(crate) fn has(map: Option<&Map<String, Value>>, key: &str) -> bool {
    map.is_some_and(|m| m.contains_key(key))
}

/// Each node's paths that `pick` returns, in tree order.
fn node_fields(spec: &Value, mut pick: impl FnMut(&Map<String, Value>, &str, &mut Vec<String>)) -> Vec<String> {
    let mut fields = Vec::new();
    for (node, path) in nodes(spec) {
        pick(node, &path, &mut fields);
    }
    fields
}

/// A node's authored styles: `style`, then each `styleWhen[i].style`.
fn styles<'a>(node: &'a Map<String, Value>, path: &str) -> Vec<(Option<&'a Value>, String)> {
    let mut slots = vec![(node.get("style"), format!("{path}.style"))];
    if let Some(Value::Array(entries)) = node.get("styleWhen") {
        slots.extend(entries.iter().enumerate().map(|(i, e)| (e.get("style"), format!("{path}.styleWhen[{i}].style"))));
    }
    slots
}

pub(crate) fn platform(renderer: Option<Renderer>) -> &'static str {
    renderer.map_or("", Renderer::name)
}

pub(crate) fn ios(renderer: Option<Renderer>) -> bool {
    renderer == Some(Renderer::Ios)
}

fn android(renderer: Option<Renderer>) -> bool {
    renderer == Some(Renderer::Android)
}

pub(crate) fn first(fields: &[String]) -> &str {
    fields.first().map_or("", String::as_str)
}

pub(crate) fn more(fields: &[String]) -> String {
    if fields.len() > 1 { format!(" (and {} more)", fields.len() - 1) } else { String::new() }
}

/// "iOS prototype agent" on iOS, "CtrlProxy" otherwise.
fn agent_or_proxy(renderer: Option<Renderer>) -> &'static str {
    if ios(renderer) { "iOS prototype agent" } else { "CtrlProxy" }
}

/// "connected CtrlProxy" on Android, "connected iOS prototype agent" otherwise.
fn device_android_first(renderer: Option<Renderer>) -> &'static str {
    if android(renderer) { "connected CtrlProxy" } else { "connected iOS prototype agent" }
}

/// "connected iOS prototype agent" on iOS, "connected CtrlProxy" otherwise.
pub(crate) fn device_ios_first(renderer: Option<Renderer>) -> &'static str {
    if ios(renderer) { "connected iOS prototype agent" } else { "connected CtrlProxy" }
}

const RELAUNCH: &str = "Relaunch the app with launchApp prototype: true to load the agent built for this AutoMobile version";
const UPDATE_PROXY: &str = "Update the connected CtrlProxy";

/// "Update the connected CtrlProxy" on Android, the iOS relaunch otherwise.
fn update_android_first(renderer: Option<Renderer>) -> &'static str {
    if android(renderer) { UPDATE_PROXY } else { RELAUNCH }
}

/// The iOS relaunch on iOS, "Update the connected CtrlProxy" otherwise.
pub(crate) fn update_ios_first(renderer: Option<Renderer>) -> &'static str {
    if ios(renderer) { RELAUNCH } else { UPDATE_PROXY }
}

// prototypeLoops.ts
pub(crate) const LOOPS: Gate = Gate {
    capability: "prototype_loops_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("attentionLoop") {
                out.push(format!("{path}.attentionLoop"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_loops_v1, required by {}. Nothing was shown. Attention loops currently require an updated Android CtrlProxy.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

// prototypeMotionTokens.ts
pub(crate) const MOTION_TOKENS: Gate = Gate {
    capability: "prototype_motion_tokens_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if has(record(node.get("animate")), "tempo") {
                out.push(format!("{path}.animate.tempo"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} renderer does not advertise prototype_motion_tokens_v1 required by {}. Nothing was shown. Update the renderer or remove animate.tempo.",
            platform(r),
            first(fields)
        )
    },
};

// prototypeContentTransition.ts
pub(crate) const CONTENT_TRANSITION: Gate = Gate {
    capability: "prototype_content_transition_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "text") && node.get("contentTransition").is_some_and(|t| t.as_str() != Some("none")) {
                out.push(format!("{path}.contentTransition"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_content_transition_v1, required by {}. Nothing was shown. Update the device agent or set contentTransition to none.",
            device_ios_first(r),
            first(fields)
        )
    },
};

// prototypeKeyframes.ts
pub(crate) const KEYFRAMES: Gate = Gate {
    capability: "prototype_keyframes_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("keyframes") {
                out.push(format!("{path}.keyframes"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_keyframes_v1, so it cannot play {}. Nothing was shown. Update the agent or remove keyframes.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

// prototypeShaders.ts
pub(crate) const CUSTOM_SHADERS: Gate = Gate {
    capability: "prototype_custom_shaders_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            for (style, at) in styles(node, path) {
                if record(style).is_some_and(|s| record(s.get("shader")).is_some()) {
                    out.push(format!("{at}.shader"));
                }
            }
        })
    },
    message: |_, r| {
        if ios(r) {
            "iOS prototype agents refuse style.shader: custom AGSL shaders are Android-only. Remove style.shader.".into()
        } else {
            "The connected CtrlProxy does not advertise prototype_custom_shaders_v1. Update CtrlProxy to a build supporting custom AGSL shaders, or remove style.shader.".into()
        }
    },
};

// prototypeIconEffects.ts
pub(crate) const ICON_EFFECTS: Gate = Gate {
    capability: "prototype_icon_effects_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "icon") && node.contains_key("effect") {
                out.push(format!("{path}.effect"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_icon_effects_v1, so it cannot run the icon effect at {}. Nothing was shown. Update the agent or remove icon.effect.",
            device_ios_first(r),
            first(fields)
        )
    },
};

fn layout_style(value: Option<&Value>) -> bool {
    let Some(style) = record(value) else { return false };
    let border = record(style.get("border"));
    ["cornerRadius", "elevation", "shadowColor", "padding"].iter().any(|k| style.contains_key(*k))
        || has(border, "color")
        || has(border, "width")
        || has(record(style.get("width")), "dp")
        || has(record(style.get("height")), "dp")
}

// prototypeMotionV3.ts
pub(crate) const MOTION_V3: Gate = Gate {
    capability: "prototype_motion_v3",
    fields: |spec, _| {
        let mut fields =
            if spec.get("motion").and_then(Value::as_str) == Some("expressive") { vec!["motion".to_owned()] } else { Vec::new() };
        fields.extend(node_fields(spec, |node, path, out| {
            if node.contains_key("press") {
                out.push(format!("{path}.press"));
            }
            let style_when = match node.get("styleWhen") {
                Some(Value::Array(entries)) => entries.iter().any(|e| layout_style(e.get("style"))),
                _ => false,
            };
            if node.contains_key("animate") && (layout_style(node.get("style")) || style_when) {
                out.push(format!("{path}.animate"));
            }
        }));
        fields
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_motion_v3, so it cannot run the motion at {}. Nothing was shown. Expressive, press and layout animate currently require an updated Android CtrlProxy.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

fn polish_style_fields(value: Option<&Value>, path: &str, out: &mut Vec<String>) {
    let style = record(value);
    for key in ["shadows", "cornerStyle"] {
        if has(style, key) {
            out.push(format!("{path}.{key}"));
        }
    }
    if has(style.and_then(|s| record(s.get("border"))), "gradient") {
        out.push(format!("{path}.border.gradient"));
    }
}

// prototypeStylePolishV2.ts
pub(crate) const STYLE_POLISH_V2: Gate = Gate {
    capability: "prototype_style_polish_v2",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            for (style, at) in styles(node, path) {
                polish_style_fields(style, &at, out);
            }
            if is_type(node, "scroll") && node.contains_key("fadeEdges") {
                out.push(format!("{path}.fadeEdges"));
            }
            if is_type(node, "image") && node.contains_key("filter") {
                out.push(format!("{path}.filter"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_style_polish_v2, so it cannot draw {}. Nothing was shown. {}, or remove layered shadows, cornerStyle, gradient borders, scroll fades and image filters.",
            device_ios_first(r),
            fields.join(", "),
            update_ios_first(r)
        )
    },
};

// prototypeAdaptive.ts
pub(crate) const ADAPTIVE: Gate = Gate {
    capability: "prototype_adaptive_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "adaptive") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} runtime does not advertise prototype_adaptive_v1, so it cannot draw adaptive at {}. Nothing was shown. Update the runtime or remove adaptive nodes.",
            platform(r),
            first(fields)
        )
    },
};

// prototypeDrawer.ts
pub(crate) const DRAWER: Gate = Gate {
    capability: "prototype_drawer_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "drawer") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_drawer_v1, so it cannot draw the drawer node at {}{}. Nothing was shown. {}, or remove drawer nodes.",
            device_android_first(r),
            first(fields),
            more(fields),
            update_android_first(r)
        )
    },
};

// prototypeTooltip.ts
pub(crate) const TOOLTIP: Gate = Gate {
    capability: "prototype_tooltip_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "tooltip") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_tooltip_v1, so it cannot draw the tooltip node at {}{}. Nothing was shown. {}, or remove tooltip nodes.",
            device_android_first(r),
            first(fields),
            more(fields),
            update_android_first(r)
        )
    },
};

// prototypeM3Expressive.ts
pub(crate) const M3_EXPRESSIVE: Gate = Gate {
    capability: "prototype_m3_expressive_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            let variant = node.get("variant").and_then(Value::as_str);
            if is_type(node, "loadingIndicator") {
                out.push(path.to_owned());
            } else if (is_type(node, "segmentedButton") && variant == Some("connected"))
                || (is_type(node, "progress") && variant == Some("wavy"))
            {
                out.push(format!("{path}.variant"));
            } else if is_type(node, "button") && record(node.get("split")).is_some() {
                out.push(format!("{path}.split"));
            } else if is_type(node, "fab") && record(node.get("menu")).is_some() {
                out.push(format!("{path}.menu"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_m3_expressive_v1, so it cannot draw {}{}. Nothing was shown. {}, or remove loadingIndicator nodes, segmentedButton variant connected, progress variant wavy, button split and fab menu.",
            device_android_first(r),
            first(fields),
            more(fields),
            if android(r) { UPDATE_PROXY } else { "The iOS agent does not draw Material 3 Expressive components yet" }
        )
    },
};

fn contract_strings(name: &str) -> Vec<&'static str> {
    crate::contract::contract()
        .raw
        .get(name)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `textFields` (`prototypeStrings.ts`): each node's display strings, opaque members skipped.
pub(crate) fn text_fields(spec: &Value) -> Vec<(String, &str)> {
    fn scan<'a>(value: &'a Value, path: &str, parent: &str, display: &[&str], opaque: &[&str], out: &mut Vec<(String, &'a str)>) {
        match value {
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    scan(child, &format!("{path}[{i}]"), parent, display, opaque, out);
                }
            }
            Value::Object(object) => {
                for (key, child) in object {
                    if opaque.contains(&key.as_str()) || matches!(key.as_str(), "child" | "children" | "screens") {
                        continue;
                    }
                    let at = format!("{path}.{key}");
                    let shown = display.contains(&key.as_str())
                        || display.contains(&format!("{parent}.{key}").as_str())
                        || key == "contentDescription";
                    match child {
                        Value::String(text) if shown => out.push((at, text)),
                        _ => scan(child, &at, key, display, opaque, out),
                    }
                }
            }
            _ => {}
        }
    }
    let (display, opaque) = (contract_strings("stringFields"), contract_strings("stringOpaqueFields"));
    let mut out = Vec::new();
    for (node, path) in nodes(spec) {
        for (key, child) in node {
            if opaque.contains(&key.as_str()) || matches!(key.as_str(), "child" | "children" | "screens") {
                continue;
            }
            let at = format!("{path}.{key}");
            match child {
                Value::String(text) if display.contains(&key.as_str()) || key == "contentDescription" => out.push((at, text.as_str())),
                _ => scan(child, &at, key, &display, &opaque, &mut out),
            }
        }
    }
    out
}

fn evaluate_message(fields: &[String], r: Option<Renderer>, capability: &str) -> String {
    format!(
        "The {} does not advertise {capability}, so it cannot evaluate {}{}. Nothing was shown. {}, or remove the unsupported fields.",
        device_ios_first(r),
        first(fields),
        more(fields),
        if ios(r) { "Relaunch the app with launchApp prototype: true" } else { UPDATE_PROXY }
    )
}

// prototypeStrings.ts
pub(crate) const STRINGS: Gate = Gate {
    capability: "prototype_strings_v1",
    fields: |spec, _| {
        let mut fields = if spec.get("strings").is_some() { vec!["strings".to_owned()] } else { Vec::new() };
        fields.extend(text_fields(spec).into_iter().filter(|(_, text)| text.contains("{t:")).map(|(path, _)| path));
        fields
    },
    message: |fields, r| evaluate_message(fields, r, "prototype_strings_v1"),
};

pub(crate) const SEMANTICS: Gate = Gate {
    capability: "prototype_semantics_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("semantics") {
                out.push(format!("{path}.semantics"));
            }
        })
    },
    message: |fields, r| evaluate_message(fields, r, "prototype_semantics_v1"),
};

/// `prototypeRemoteImageFields`, including a bottom accessory's own tree.
fn remote_image_fields(spec: &Value) -> Vec<String> {
    node_fields(spec, |node, path, out| {
        if let Some(accessory) = record(node.get("ios")).and_then(|ios| ios.get("bottomAccessory")).filter(|a| a.is_object()) {
            let nested = serde_json::json!({ "root": accessory });
            out.extend(remote_image_fields(&nested).into_iter().map(|f| format!("{path}.ios.bottomAccessory{}", &f[4..])));
        }
        if is_type(node, "image") {
            for key in ["url", "placeholder", "error", "crossfade", "via"] {
                if node.contains_key(key) {
                    out.push(format!("{path}.{key}"));
                }
            }
        }
    })
}

pub(crate) const REMOTE_IMAGE: Gate = Gate {
    capability: "prototype_remote_image_v1",
    fields: |spec, _| remote_image_fields(spec),
    message: |fields, r| {
        format!(
            "The {} device does not advertise prototype_remote_image_v1; remote image fields at {} must be replaced with a bundled asset: remove url and remote-image options. Nothing was shown.",
            platform(r),
            fields.join(", ")
        )
    },
};

// prototypeFormatCapability.ts
pub(crate) const NESTED_REPEAT: Gate = Gate {
    capability: "prototype_nested_repeat_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            let items = record(node.get("repeat")).and_then(|r| r.get("items"));
            if has(record(items), "field") {
                out.push(format!("{path}.repeat.items.field"));
            }
            if let Some(Value::Array(rows)) = items
                && rows.iter().any(|row| row.as_object().is_some_and(|r| r.values().any(Value::is_array)))
            {
                out.push(format!("{path}.repeat.items"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} renderer does not advertise prototype_nested_repeat_v1 required by {}. Nothing was shown. Update the renderer or remove the inner repeat.",
            platform(r),
            first(fields)
        )
    },
};

pub(crate) const DERIVE: Gate = Gate {
    capability: "prototype_derive_v1",
    fields: |spec, _| {
        let mut fields: Vec<String> = record(spec.get("derive"))
            .into_iter()
            .flatten()
            .filter(|(_, entry)| has(entry.as_object(), "collection"))
            .map(|(name, _)| format!("derive.{name}.collection"))
            .collect();
        let mut scan = |_: &Value, at: &str, kind: &'static str| {
            if matches!(kind, "derivedCondition" | "derivedBinding" | "equalsKey") {
                fields.push(at.to_owned());
            }
        };
        let mut repeats = Vec::new();
        for (node, path) in nodes(spec) {
            crate::fields::node_fields(node, &path, false, &mut scan);
            if has(record(record(node.get("repeat")).and_then(|r| r.get("items"))), "derived") {
                repeats.push(format!("{path}.repeat.items.derived"));
            }
        }
        crate::fields::handler_fields(spec, &mut scan);
        fields.extend(repeats);
        fields
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_derive_v1 required by {}. Nothing was shown. Update the connected renderer or use literal rows.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

pub(crate) const DERIVE_FIRST: Gate = Gate {
    capability: "prototype_derive_first_v1",
    fields: |spec, _| {
        record(spec.get("derive"))
            .into_iter()
            .flatten()
            .filter(|(_, entry)| entry.as_object().is_some_and(crate::derive::reads_first))
            .map(|(name, _)| format!("derive.{name}.reduce"))
            .collect()
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_derive_first_v1 required by {}. Nothing was shown. Update the connected renderer or repeat over a collection with limit 1.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

pub(crate) const FORMAT: Gate = Gate {
    capability: "prototype_format_v1",
    fields: |spec, _| {
        let formats = record(spec.get("derive"))
            .into_iter()
            .flatten()
            .any(|(_, entry)| !has(entry.as_object(), "collection") || has(entry.as_object(), "format"));
        let mut fields = if formats { vec!["derive".to_owned()] } else { Vec::new() };
        fields.extend(node_fields(spec, |node, path, out| {
            if has(record(node.get("repeat")), "derive") {
                out.push(format!("{path}.repeat.derive"));
            }
        }));
        fields
    },
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_format_v1, so it cannot format values at {}. Nothing was shown. Update the connected renderer, or use literal display strings.",
            agent_or_proxy(r),
            first(fields)
        )
    },
};

fn string_condition_fields(value: Option<&Value>, path: &str, out: &mut Vec<String>) {
    let Some(condition) = record(value) else { return };
    for key in ["contains", "startsWith", "lengthGt", "lengthLt"] {
        if condition.contains_key(key) {
            out.push(format!("{path}.{key}"));
        }
    }
    if condition.get("not").is_some_and(truthy) {
        string_condition_fields(condition.get("not"), &format!("{path}.not"), out);
    }
    for form in ["all", "any"] {
        if let Some(Value::Array(children)) = condition.get(form) {
            for (i, child) in children.iter().enumerate() {
                string_condition_fields(Some(child), &format!("{path}.{form}[{i}]"), out);
            }
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

// prototypeStringConditions.ts
pub(crate) const STRING_CONDITIONS: Gate = Gate {
    capability: "prototype_string_conditions_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            string_condition_fields(node.get("visibleWhen"), &format!("{path}.visibleWhen"), out);
            string_condition_fields(node.get("enabledWhen"), &format!("{path}.enabledWhen"), out);
            if let Some(Value::Array(entries)) = node.get("styleWhen") {
                for (i, entry) in entries.iter().enumerate() {
                    string_condition_fields(entry.get("when"), &format!("{path}.styleWhen[{i}].when"), out);
                }
            }
            if is_type(node, "textField") {
                if node.contains_key("errorWhen") {
                    out.push(format!("{path}.errorWhen"));
                    string_condition_fields(node.get("errorWhen"), &format!("{path}.errorWhen"), out);
                }
                if node.contains_key("errorText") {
                    out.push(format!("{path}.errorText"));
                }
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_string_conditions_v1, so it cannot evaluate {}{}. Nothing was shown. {}, or remove string conditions and textField errorWhen/errorText.",
            device_ios_first(r),
            first(fields),
            more(fields),
            update_ios_first(r)
        )
    },
};

// prototypeScrollMotion.ts
pub(crate) const SCROLL_MOTION: Gate = Gate {
    capability: "prototype_scroll_motion_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            for key in ["scrollTransition", "scrollLinked"] {
                if node.contains_key(key) {
                    out.push(format!("{path}.{key}"));
                }
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} renderer does not advertise prototype_scroll_motion_v1 required by {}. Nothing was shown. Update the renderer or remove scroll motion.",
            platform(r),
            first(fields)
        )
    },
};

/// `prototypePlatformNamespaceFields`: a node's `ios`/`android` block (an iOS block of glass keys
/// alone needs only the glass gate), then `window` and `theme`.
fn platform_namespace_fields(spec: &Value, name: &str) -> Vec<String> {
    let mut paths = node_fields(spec, |node, path, out| {
        let Some(namespace) = record(node.get(name)) else { return };
        let glass_only = name == "ios"
            && !namespace.is_empty()
            && namespace.keys().all(|k| crate::capability::GLASS_NAMESPACE_FIELDS.contains(&k.as_str()));
        if !glass_only {
            out.push(format!("{path}.{name}"));
        }
    });
    for key in ["window", "theme"] {
        if record(record(spec.get(key)).and_then(|o| o.get(name))).is_some() {
            paths.push(format!("{key}.{name}"));
        }
    }
    paths
}

// prototypePlatformNamespace.ts
pub(crate) const PLATFORM_NAMESPACE: Gate = Gate {
    capability: "prototype_platform_namespace_v1",
    fields: |spec, renderer| match renderer {
        Some(r) => platform_namespace_fields(spec, r.name()),
        None => [platform_namespace_fields(spec, "ios"), platform_namespace_fields(spec, "android")].concat(),
    },
    message: |fields, r| {
        format!(
            "The connected {} renderer does not advertise prototype_platform_namespace_v1, required for {}. Nothing was shown or patched. Update the renderer or omit the {} namespace blocks.",
            platform(r),
            first(fields),
            platform(r)
        )
    },
};

/// A `{light, dark}` pair; a `{data: "/pointer"}` media binding is not one.
fn pair_at(value: Option<&Value>, path: String, out: &mut Vec<String>) {
    if record(value).is_some_and(|pair| !pair.contains_key("data")) {
        out.push(path);
    }
}

/// A slot that took hex only before: a pair or a role name both need the capability.
fn newly_themed(value: Option<&Value>, path: String, out: &mut Vec<String>) {
    let themed = match value {
        Some(Value::Object(_)) => true,
        Some(Value::String(text)) => !text.starts_with('#'),
        _ => false,
    };
    if themed {
        out.push(path);
    }
}

pub(crate) fn list(value: Option<&Value>) -> &[Value] {
    match value {
        Some(Value::Array(items)) => items,
        _ => &[],
    }
}

fn theme_style_fields(value: Option<&Value>, path: &str, out: &mut Vec<String>) {
    let Some(style) = record(value) else { return };
    for key in ["background", "color", "shadowColor"] {
        pair_at(style.get(key), format!("{path}.{key}"), out);
    }
    for (i, shadow) in list(style.get("shadows")).iter().enumerate() {
        pair_at(shadow.get("color"), format!("{path}.shadows[{i}].color"), out);
    }
    let border = record(style.get("border"));
    for (i, stop) in list(border.and_then(|b| record(b.get("gradient"))).and_then(|g| g.get("stops"))).iter().enumerate() {
        newly_themed(stop.get("color"), format!("{path}.border.gradient.stops[{i}].color"), out);
    }
    pair_at(record(style.get("glass")).and_then(|g| g.get("tint")), format!("{path}.glass.tint"), out);
    pair_at(border.and_then(|b| b.get("color")), format!("{path}.border.color"), out);
    for (i, stop) in list(record(style.get("gradient")).and_then(|g| g.get("stops"))).iter().enumerate() {
        newly_themed(stop.get("color"), format!("{path}.gradient.stops[{i}].color"), out);
    }
}

// prototypeThemeModes.ts
pub(crate) const THEME_MODES: Gate = Gate {
    capability: "prototype_theme_modes_v1",
    fields: |spec, _| {
        if !spec.is_object() {
            return Vec::new();
        }
        let colors = record(record(spec.get("theme")).and_then(|t| t.get("colors")));
        let mut fields: Vec<String> = ["light", "dark"].iter().filter(|m| has(colors, m)).map(|m| format!("theme.colors.{m}")).collect();
        newly_themed(
            record(record(spec.get("window")).and_then(|w| w.get("placement"))).and_then(|p| p.get("scrim")),
            "window.placement.scrim".into(),
            &mut fields,
        );
        fields.extend(node_fields(spec, |node, path, out| {
            pair_at(record(node.get("filter")).and_then(|f| f.get("tint")), format!("{path}.filter.tint"), out);
            theme_style_fields(node.get("style"), &format!("{path}.style"), out);
            for (i, entry) in list(node.get("styleWhen")).iter().enumerate() {
                theme_style_fields(entry.get("style"), &format!("{path}.styleWhen[{i}].style"), out);
            }
            if is_type(node, "image") {
                pair_at(node.get("asset"), format!("{path}.asset"), out);
            }
            if is_type(node, "bottomSheet") || is_type(node, "drawer") {
                newly_themed(node.get("scrim"), format!("{path}.scrim"), out);
            }
            for (i, item) in list(node.get("items")).iter().enumerate() {
                pair_at(item.get("image"), format!("{path}.items[{i}].image"), out);
            }
        }));
        fields
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_theme_modes_v1, so it cannot draw the per-mode value at {}{}: {{light, dark}} color and image pairs, role names in gradient stops and scrims, and theme.colors.light / theme.colors.dark. Nothing was shown. {}, or use a single hex value, a role name where one was already allowed, or one asset id.",
            device_ios_first(r),
            first(fields),
            more(fields),
            update_ios_first(r)
        )
    },
};

/// The iOS-first refusal most gates share: device, feature at the first field, the remedy.
fn feature_message(fields: &[String], r: Option<Renderer>, capability: &str, what: &str, remedy: &str) -> String {
    format!(
        "The {} does not advertise {capability}, so it cannot {what} at {}{}. Nothing was shown. {}, {remedy}.",
        device_ios_first(r),
        first(fields),
        more(fields),
        update_ios_first(r)
    )
}

/// The same refusal, Android first (the gates whose wording checks for Android).
fn feature_message_android(fields: &[String], r: Option<Renderer>, capability: &str, what: &str, remedy: &str) -> String {
    format!(
        "The {} does not advertise {capability}, so it cannot {what} at {}{}. Nothing was shown. {}, {remedy}.",
        device_android_first(r),
        first(fields),
        more(fields),
        update_android_first(r)
    )
}

/// `dataPlaceholderSpans`: each `{<prefix>/pointer}` placeholder as (pointer, start, end), by a
/// plain scan in UTF-16 units bounded by the pointer length limit.
pub(crate) fn placeholder_spans(text: &str, prefix: &str) -> Vec<(String, usize, usize)> {
    placeholder_spans_where(text, prefix, crate::pointer::is_data_pointer)
}

/// `dataPlaceholderSpans` with its own validity test (`{derived:name}` takes a state key).
pub(crate) fn placeholder_spans_where(text: &str, prefix: &str, valid: impl Fn(&str) -> bool) -> Vec<(String, usize, usize)> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let prefix: Vec<u16> = prefix.encode_utf16().collect();
    let limit = crate::contract::contract().limits.count("MAX_PROTOTYPE_DATA_POINTER_LENGTH");
    let mut spans = Vec::new();
    let mut cursor = 0;
    while cursor < units.len() {
        if units[cursor] != u16::from(b'{') || !units[cursor + 1..].starts_with(&prefix) {
            cursor += 1;
            continue;
        }
        let end = units.len().min(cursor + 2 + prefix.len() + limit);
        let mut close = cursor + 1;
        while close < end && units[close] != u16::from(b'}') {
            close += 1;
        }
        let pointer = if close < end { String::from_utf16_lossy(&units[cursor + 1 + prefix.len()..close]) } else { String::new() };
        if valid(&pointer) {
            spans.push((pointer, cursor, close + 1));
            cursor = close + 1;
        } else {
            cursor += 1;
        }
    }
    spans
}

fn has_data_placeholder(text: &str) -> bool {
    !placeholder_spans(text, "data:").is_empty()
}

fn data_condition_fields(value: Option<&Value>, path: &str, out: &mut Vec<String>) {
    let Some(condition) = record(value) else { return };
    if condition.contains_key("data") {
        out.push(format!("{path}.data"));
    }
    data_condition_fields(condition.get("not"), &format!("{path}.not"), out);
    for form in ["all", "any"] {
        for (i, child) in list(condition.get(form)).iter().enumerate() {
            data_condition_fields(Some(child), &format!("{path}.{form}[{i}]"), out);
        }
    }
}

/// `usesAtNode` (`prototypeData.ts`): the node's own data model uses.
fn data_uses_at_node(node: &Map<String, Value>, path: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let repeat = record(node.get("repeat"));
    if record(repeat.and_then(|r| r.get("items"))).is_some() {
        fields.push(format!("{path}.repeat.items"));
    }
    if has(repeat, "key") {
        fields.push(format!("{path}.repeat.key"));
    }
    crate::fields::node_fields(node, path, false, &mut |value, at, kind| {
        let binding = kind == "emitBinding" && value.get("data").is_some_and(Value::is_string);
        let text = kind == "text" && value.as_str().is_some_and(has_data_placeholder);
        if binding || text {
            fields.push(at.to_owned());
        }
    });
    if is_type(node, "icon") && has(record(record(node.get("effect")).and_then(|e| e.get("trigger"))), "data") {
        fields.push(format!("{path}.effect.trigger.data"));
    }
    if is_type(node, "image") && record(node.get("asset")).and_then(|a| a.get("data")).is_some_and(Value::is_string) {
        fields.push(format!("{path}.asset"));
    }
    for (i, item) in list(node.get("items")).iter().enumerate() {
        if record(item.get("image")).and_then(|a| a.get("data")).is_some_and(Value::is_string) {
            fields.push(format!("{path}.items[{i}].image"));
        }
    }
    data_condition_fields(node.get("enabledWhen"), &format!("{path}.enabledWhen"), &mut fields);
    data_condition_fields(node.get("visibleWhen"), &format!("{path}.visibleWhen"), &mut fields);
    data_condition_fields(node.get("errorWhen"), &format!("{path}.errorWhen"), &mut fields);
    for (i, entry) in list(node.get("styleWhen")).iter().enumerate() {
        data_condition_fields(entry.get("when"), &format!("{path}.styleWhen[{i}].when"), &mut fields);
    }
    fields
}

/// `documentFields`: the uses found at their document positions (`a.b`, `a[0]`).
fn document_fields(value: &Value, path: &str, uses: &[String], out: &mut Vec<String>) {
    if uses.iter().any(|u| u == path) {
        out.push(path.to_owned());
        return;
    }
    match value {
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                document_fields(child, &format!("{path}[{i}]"), uses, out);
            }
        }
        Value::Object(object) => {
            for (key, child) in object {
                document_fields(child, &format!("{path}.{key}"), uses, out);
            }
        }
        _ => {}
    }
}

fn is_child_key(node: &Map<String, Value>, key: &str) -> bool {
    matches!(key, "child" | "children" | "screens" | "header" | "footer")
        || (is_type(node, "adaptive") && matches!(key, "list" | "detail" | "content" | "main" | "supporting"))
}

/// `prototypeNodeChildren` for one member: the child nodes under `key`.
fn children_at<'a>(node: &'a Map<String, Value>, key: &str, path: &str) -> Vec<(&'a Map<String, Value>, String)> {
    let Some(value) = node.get(key) else { return Vec::new() };
    let single = key == "child"
        || (is_type(node, "list") && matches!(key, "header" | "footer"))
        || (is_type(node, "adaptive") && matches!(key, "list" | "detail" | "content" | "main" | "supporting"));
    match value {
        Value::Object(child) if single => vec![(child, format!("{path}.{key}"))],
        Value::Array(items) if key == "children" => {
            items.iter().enumerate().filter_map(|(i, c)| c.as_object().map(|c| (c, format!("{path}.children[{i}]")))).collect()
        }
        Value::Object(screens) if key == "screens" => screens
            .iter()
            .filter_map(|(name, c)| {
                c.as_object().map(|c| (c, format!("{path}.screens[{}]", crate::json::stringify(&Value::String(name.clone())))))
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn data_model_node_fields(node: &Map<String, Value>, path: &str, out: &mut Vec<String>) {
    let uses = data_uses_at_node(node, path);
    for (key, child) in node {
        if is_child_key(node, key) {
            for (child, at) in children_at(node, key, path) {
                data_model_node_fields(child, &at, out);
            }
        } else {
            document_fields(child, &format!("{path}.{key}"), &uses, out);
        }
    }
}

fn data_model_fields(spec: &Value) -> Vec<String> {
    let Some(object) = spec.as_object() else { return Vec::new() };
    let mut fields = if object.contains_key("data") { vec!["data".to_owned()] } else { Vec::new() };
    if let Some(root) = record(object.get("root")) {
        data_model_node_fields(root, "root", &mut fields);
    }
    fields
}

/// `prototypeLazyListFields`: list nodes, `prependData` actions and `request.append`.
fn lazy_list_fields(spec: &Value) -> Vec<String> {
    let mut fields = Vec::new();
    let mut visit = |value: &Value, at: &str, kind: &'static str| {
        if kind == "prependData" {
            fields.push(at.to_owned());
        }
        if kind == "request" && has(value.as_object(), "append") {
            fields.push(format!("{at}.append"));
        }
    };
    let mut lists = Vec::new();
    for (node, path) in nodes(spec) {
        if is_type(node, "list") {
            lists.push(path.clone());
        }
        crate::fields::node_fields(node, &path, false, &mut visit);
    }
    crate::fields::handler_fields(spec, &mut visit);
    lists.extend(fields);
    lists
}

// prototypeData.ts (with prototypeLazyList.ts's fields)
pub(crate) const DATA_MODEL: Gate = Gate {
    capability: "prototype_data_model_v1",
    fields: |spec, _| {
        let mut fields = data_model_fields(spec);
        for field in lazy_list_fields(spec) {
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
        fields
    },
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_data_model_v1",
            "resolve the data binding",
            "or inline the content as literal repeat.items, state keys and literal text",
        )
        .replacen(
            ". Nothing was shown.",
            ": a top-level data object, repeat.items {path}, repeat.key, {data: pointer} conditions and {data:/pointer} text placeholders. Nothing was shown.",
            1,
        )
    },
};

/// `textFieldFields`: a textField's gated members.
fn text_field_fields(spec: &Value, gated: &[&str]) -> Vec<String> {
    node_fields(spec, |node, path, out| {
        if is_type(node, "textField") {
            out.extend(node.keys().filter(|k| gated.contains(&k.as_str())).map(|k| format!("{path}.{k}")));
        }
    })
}

// prototypeTextFieldOptions.ts
pub(crate) const TEXT_FIELD_OPTIONS: Gate = Gate {
    capability: "prototype_text_field_options_v1",
    fields: |spec, _| {
        text_field_fields(
            spec,
            &["label", "variant", "supportingText", "keyboardType", "secure", "multiline", "minLines", "maxLines", "maxLength"],
        )
    },
    message: |fields, r| {
        feature_message(fields, r, "prototype_text_field_options_v1", "render the textField options", "or drop the textField options")
    },
};

pub(crate) const TEXT_FIELD_ACTIONS: Gate = Gate {
    capability: "prototype_text_field_actions_v1",
    fields: |spec, _| text_field_fields(spec, &["trailingIcon", "imeAction", "onSubmit"]),
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_text_field_actions_v1",
            "draw or run the textField action",
            "or drop trailingIcon, imeAction and onSubmit",
        )
    },
};

pub(crate) const TEXT_FIELD_LEADING_ICON: Gate = Gate {
    capability: "prototype_text_field_leading_icon_v1",
    fields: |spec, _| text_field_fields(spec, &["leadingIcon"]),
    message: |fields, r| {
        feature_message(fields, r, "prototype_text_field_leading_icon_v1", "draw the textField leadingIcon", "or drop leadingIcon")
    },
};

// prototypeFlowGrid.ts
pub(crate) const FLOW_GRID: Gate = Gate {
    capability: "prototype_flow_grid_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "flow") || is_type(node, "grid") {
                out.push(path.to_owned());
            }
            if node.contains_key("span") {
                out.push(format!("{path}.span"));
            }
            if has(record(node.get("style")), "runSpacing") {
                out.push(format!("{path}.style.runSpacing"));
            }
            for (i, entry) in list(node.get("styleWhen")).iter().enumerate() {
                if has(record(entry.get("style")), "runSpacing") {
                    out.push(format!("{path}.styleWhen[{i}].style.runSpacing"));
                }
            }
        })
    },
    message: |fields, r| {
        let feature = if first(fields).ends_with(".runSpacing") {
            "runSpacing value"
        } else if first(fields).ends_with(".span") {
            "span value"
        } else {
            "flow or grid node"
        };
        feature_message(
            fields,
            r,
            "prototype_flow_grid_v1",
            &format!("draw the {feature}"),
            "or replace flow/grid with row/column/box containers and remove runSpacing/span",
        )
    },
};

/// `prototypePagerOptionFields`: a pager's named members.
fn pager_option_fields(spec: &Value, names: &[&str]) -> Vec<String> {
    node_fields(spec, |node, path, out| {
        if is_type(node, "pager") {
            out.extend(node.keys().filter(|k| names.contains(&k.as_str())).map(|k| format!("{path}.{k}")));
        }
    })
}

pub(crate) const PAGER_STATE_KEY: Gate = Gate {
    capability: "prototype_pager_state_key_v1",
    fields: |spec, _| pager_option_fields(spec, &["stateKey"]),
    message: |fields, r| {
        format!(
            "The connected {} does not advertise prototype_pager_state_key_v1 required by {}. Nothing was shown. {}, or remove pager.stateKey.",
            if ios(r) { "iOS prototype agent" } else { "CtrlProxy" },
            first(fields),
            if ios(r) { "Relaunch with launchApp prototype: true" } else { "Update CtrlProxy" }
        )
    },
};

// prototypePagerOptions.ts
pub(crate) const PAGER_OPTIONS: Gate = Gate {
    capability: "prototype_pager_options_v1",
    fields: |spec, _| pager_option_fields(spec, &["axis", "pageSpacing", "peek", "pageSize"]),
    message: |fields, r| {
        feature_message(fields, r, "prototype_pager_options_v1", "draw the pager option", "or remove the pager options").replacen(
            ". Nothing was shown.",
            ": axis, pageSpacing, peek and pageSize. Nothing was shown.",
            1,
        )
    },
};

// prototypeGestures.ts: node types whose contract variant has both gesture fields.
pub(crate) const GESTURES: Gate = Gate {
    capability: "prototype_gestures_v1",
    fields: |spec, _| {
        let variants = crate::contract::contract().definition("node").map(|n| &n.variants);
        node_fields(spec, |node, path, out| {
            let kind = node.get("type").and_then(Value::as_str).unwrap_or_default();
            let gestured = variants
                .and_then(|v| v.get(kind))
                .is_some_and(|variant| ["onLongPress", "onDoubleTap"].iter().all(|f| variant.fields.contains_key(*f)));
            if gestured {
                for field in ["onLongPress", "onDoubleTap"] {
                    if node.contains_key(field) {
                        out.push(format!("{path}.{field}"));
                    }
                }
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_gestures_v1, so it cannot run gesture fields: {}. Nothing was shown. {}, or remove onLongPress and onDoubleTap.",
            device_android_first(r),
            fields.join(", "),
            update_android_first(r)
        )
    },
};

// prototypeCarousel.ts
pub(crate) const CAROUSEL: Gate = Gate {
    capability: "prototype_carousel_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "carousel") {
                out.push(path.to_owned());
            }
            if is_type(node, "pager") {
                for field in ["indicator", "indicatorPlacement"] {
                    if node.contains_key(field) {
                        out.push(format!("{path}.{field}"));
                    }
                }
            }
        })
    },
    message: |fields, r| {
        let indicator = [".indicator", ".indicatorPlacement"].iter().any(|f| first(fields).ends_with(f));
        feature_message_android(
            fields,
            r,
            "prototype_carousel_v1",
            &format!("draw the {}", if indicator { "pager indicator" } else { "carousel node" }),
            "or remove carousel nodes and pager indicator",
        )
    },
};

// prototypeRefresh.ts
pub(crate) const REFRESH: Gate = Gate {
    capability: "prototype_refresh_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if (is_type(node, "scroll") || is_type(node, "list")) && node.contains_key("refresh") {
                out.push(format!("{path}.refresh"));
            }
        })
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_refresh_v1, so it cannot draw pull-to-refresh at {}. Nothing was shown. {}, or remove scroll.refresh.",
            device_android_first(r),
            fields.join(", "),
            update_android_first(r)
        )
    },
};

// prototypeSwipeActions.ts
pub(crate) const SWIPE_ACTIONS: Gate = Gate {
    capability: "prototype_swipe_actions_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("swipeActions") && (is_type(node, "row") || is_type(node, "listItem")) {
                out.push(format!("{path}.swipeActions"));
            }
        })
    },
    message: |fields, r| {
        feature_message_android(fields, r, "prototype_swipe_actions_v1", "draw the swipeActions", "or remove swipeActions")
    },
};

// prototypeSearchBar.ts
pub(crate) const SEARCH_BAR: Gate = Gate {
    capability: "prototype_search_bar_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "searchBar") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_search_bar_v1",
            "render the searchBar",
            "or use a textField with ordinary result nodes and buttons",
        )
    },
};

// prototypeData.ts
pub(crate) const MENUS: Gate = Gate {
    capability: "prototype_menus_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "menu") || is_type(node, "select") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        feature_message(fields, r, "prototype_menus_v1", "render the menu or select", "or replace menu/select with buttons and radioGroup")
    },
};

/// simee's own (#4073): a long-press menu, and a popover that is a sheet where the window is narrow.
pub(crate) const CONTEXT_MENU: Gate = Gate {
    capability: "prototype_context_menu_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "contextMenu") || is_type(node, "popover") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_context_menu_v1",
            "render the contextMenu or popover",
            "or use onLongPress with a menu, and a dialog or bottomSheet",
        )
    },
};

// prototypeLazyList.ts
pub(crate) const LAZY_LIST: Gate = Gate {
    capability: "prototype_lazy_list_v1",
    fields: |spec, _| lazy_list_fields(spec),
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_lazy_list_v1",
            "run the lazy list feature",
            "or use a plain scroll without request.append or prependData",
        )
    },
};

// prototypeBackdrop.ts
pub(crate) const BACKDROP: Gate = Gate {
    capability: "prototype_backdrop_v1",
    fields: |spec, _| if has(record(spec.get("window")), "backdrop") { vec!["window.backdrop".into()] } else { Vec::new() },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_backdrop_v1, so it would ignore {} and draw a plain window. Nothing was shown. {}, or remove window.backdrop (a scrim color on the placement still dims what is behind).",
            device_ios_first(r),
            first(fields),
            update_ios_first(r)
        )
    },
};

// prototypeMediaItems.ts
pub(crate) const MEDIA_ITEMS: Gate = Gate {
    capability: "prototype_platform_media_items_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if has(record(node.get("asset")), "data") && is_type(node, "image") {
                out.push(format!("{path}.asset.data"));
            }
            for (i, item) in list(node.get("items")).iter().enumerate() {
                if has(record(item.get("image")), "data") {
                    out.push(format!("{path}.items[{i}].image.data"));
                }
            }
        })
    },
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_platform_media_items_v1",
            "resolve the device media item bound",
            "or use an uploaded asset id",
        )
    },
};

const LOADING_SKIPPED: [&str; 6] = ["child", "children", "screens", "payload", "repeat", "data"];

fn loading_scan(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for (i, entry) in items.iter().enumerate() {
                loading_scan(entry, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(object) => {
            for (key, child) in object {
                if key == "empty" || key == "shimmer" {
                    out.push(format!("{path}.{key}"));
                } else if !LOADING_SKIPPED.contains(&key.as_str()) {
                    loading_scan(child, &format!("{path}.{key}"), out);
                }
            }
        }
        _ => {}
    }
}

// prototypeLoadingStates.ts
pub(crate) const LOADING_STATES: Gate = Gate {
    capability: "prototype_loading_states_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            for (key, value) in node {
                if !LOADING_SKIPPED.contains(&key.as_str()) {
                    loading_scan(value, &format!("{path}.{key}"), out);
                }
            }
        })
    },
    message: |fields, r| {
        feature_message(fields, r, "prototype_loading_states_v1", "evaluate", "or use a statusKey condition and a plain placeholder")
            .replacen("cannot evaluate at ", "cannot evaluate ", 1)
    },
};

fn window_control_message(capability: &str, fields: &[String], remove: &str) -> String {
    format!(
        "The connected device does not advertise {capability}, required by {}. Nothing was shown. Update the agent or remove these {remove}.",
        fields.join(", ")
    )
}

// prototypeWindowControls.ts
pub(crate) const WINDOW_CONTROLS: Gate = Gate {
    capability: "prototype_platform_window_controls_v1",
    fields: |spec, _| {
        let window = record(spec.get("window"));
        ["keepScreenOn", "brightness", "orientation", "statusBar"]
            .iter()
            .filter(|f| has(window, f))
            .map(|f| format!("window.{f}"))
            .collect()
    },
    message: |fields, _| window_control_message("prototype_platform_window_controls_v1", fields, "fields"),
};

pub(crate) const LAYOUT_DIRECTION: Gate = Gate {
    capability: "prototype_layout_direction_v1",
    fields: |spec, _| if has(record(spec.get("window")), "layoutDirection") { vec!["window.layoutDirection".into()] } else { Vec::new() },
    message: |fields, _| window_control_message("prototype_layout_direction_v1", fields, "fields"),
};

pub(crate) const HIDE_KEYBOARD: Gate = Gate {
    capability: "prototype_hide_keyboard_v1",
    fields: |spec, _| fields_of_kind(spec, "hideKeyboard"),
    message: |fields, _| window_control_message("prototype_hide_keyboard_v1", fields, "actions"),
};

// prototypeWindowMotion.ts
pub(crate) const WINDOW_MOTION: Gate = Gate {
    capability: "prototype_window_motion_v1",
    fields: |spec, _| {
        let mut fields = if has(record(spec.get("window")), "transition") { vec!["window.transition".to_owned()] } else { Vec::new() };
        fields.extend(node_fields(spec, |node, path, out| {
            if has(record(node.get("repeat")), "stagger") {
                out.push(format!("{path}.repeat.stagger"));
            }
        }));
        fields
    },
    message: |fields, _| window_control_message("prototype_window_motion_v1", fields, "fields"),
};

/// `prototypeTransitionType`: a transition's type in either form.
fn transition_type(transition: Option<&Value>) -> Option<&str> {
    match transition {
        Some(Value::String(text)) => Some(text),
        Some(Value::Object(map)) => map.get("type").and_then(Value::as_str),
        _ => None,
    }
}

// prototypeMotionV2.ts
pub(crate) const MOTION_V2: Gate = Gate {
    capability: "prototype_motion_v2",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("animate") {
                out.push(format!("{path}.animate"));
            }
            if !is_type(node, "stack") && matches!(transition_type(node.get("transition")), Some("slideStart" | "slideEnd" | "scale")) {
                out.push(format!("{path}.transition"));
            }
            for (style, at) in styles(node, path) {
                for field in ["scale", "rotation"] {
                    if has(record(style), field) {
                        out.push(format!("{at}.{field}"));
                    }
                }
            }
            if is_type(node, "image") && node.contains_key("zoomable") {
                out.push(format!("{path}.zoomable"));
            }
        })
    },
    message: |fields, r| {
        feature_message(
            fields,
            r,
            "prototype_motion_v2",
            "run the motion",
            "or use instant styleWhen changes and the fade, expand or slide transitions",
        )
    },
};

// prototypeChoreography.ts
pub(crate) const CHOREOGRAPHY: Gate = Gate {
    capability: "prototype_choreography_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            let transition = node.get("transition");
            let object_form = transition.is_some_and(Value::is_object);
            let blur = transition.and_then(Value::as_str) == Some("blurReplace");
            if !is_type(node, "stack") && (object_form || blur) {
                out.push(format!("{path}.transition"));
            }
            if node.contains_key("stagger") {
                out.push(format!("{path}.stagger"));
            }
        })
    },
    message: |fields, r| {
        feature_message(fields, r, "prototype_choreography_v1", "run the choreography", "or use plain transition names and no stagger")
    },
};

// prototypeEffects.ts
pub(crate) const EFFECTS: Gate = Gate {
    capability: "prototype_effects_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            for (style, at) in styles(node, path) {
                if has(record(style), "effects") {
                    out.push(format!("{at}.effects"));
                }
            }
        })
    },
    message: |fields, r| feature_message(fields, r, "prototype_effects_v1", "draw the effects", "or remove style.effects"),
};

// prototypeChart.ts
pub(crate) const CHART: Gate = Gate {
    capability: "prototype_chart_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if is_type(node, "chart") {
                out.push(path.to_owned());
            }
        })
    },
    message: |fields, r| feature_message(fields, r, "prototype_chart_v1", "render the chart", "or show the values as text"),
};

/// `prototypeRichTextFields`: a generic walk of the whole spec, opaque members skipped and child
/// nodes reached only through their node slots.
fn rich_text_fields(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                rich_text_fields(item, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("text") && object.contains_key("spans") {
                out.push(format!("{path}.spans"));
            }
            for (key, child) in object {
                if matches!(key.as_str(), "data" | "state" | "payload" | "props" | "items") {
                    continue;
                }
                if matches!(key.as_str(), "child" | "children" | "screens") {
                    for (node, at) in children_at(object, key, path) {
                        rich_text_fields(&Value::Object(node.clone()), &at, out);
                    }
                } else {
                    rich_text_fields(child, &if path.is_empty() { key.clone() } else { format!("{path}.{key}") }, out);
                }
            }
        }
        _ => {}
    }
}

// prototypeRichText.ts
pub(crate) const RICH_TEXT: Gate = Gate {
    capability: "prototype_rich_text_v1",
    fields: |spec, _| {
        let mut fields = Vec::new();
        rich_text_fields(spec, "", &mut fields);
        fields
    },
    message: |fields, r| feature_message(fields, r, "prototype_rich_text_v1", "draw the rich text", "or use plain text instead of spans"),
};

// prototypeChatScroll.ts
pub(crate) const CHAT_SCROLL: Gate = Gate {
    capability: "prototype_chat_scroll_v1",
    fields: |spec, _| {
        let mut fields = node_fields(spec, |node, path, out| {
            if is_type(node, "scroll")
                && let Some(option) = ["reverse", "stickToEnd", "atEndKey", "onStartReached"].iter().find(|o| node.contains_key(**o))
            {
                out.push(format!("{path}.{option}"));
            }
        });
        fields.extend(fields_of_kind(spec, "scrollTo"));
        fields
    },
    message: |fields, r| feature_message(fields, r, "prototype_chat_scroll_v1", "run the chat scroll", "or use a plain scroll"),
};

/// `prototypeChecksFields`: a generic walk from the root node; `body.form` entries are values,
/// opaque members are skipped and child nodes are reached through their node slots.
fn checks_fields(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                checks_fields(item, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(object) => {
            for (key, child) in object {
                if key == "body"
                    && let Some(form) = record(child.get("form"))
                {
                    for (name, entry) in form {
                        checks_fields(entry, &format!("{path}.body.form.{name}"), out);
                    }
                    continue;
                }
                if matches!(key.as_str(), "payload" | "data" | "state" | "repeat") {
                    continue;
                }
                if matches!(key.as_str(), "checks" | "validateOn" | "enabledWhen" | "valid" | "requireValid") {
                    out.push(format!("{path}.{key}"));
                } else if matches!(key.as_str(), "child" | "children" | "screens") {
                    for (node, at) in children_at(object, key, path) {
                        checks_fields(&Value::Object(node.clone()), &at, out);
                    }
                } else {
                    checks_fields(child, &format!("{path}.{key}"), out);
                }
            }
        }
        _ => {}
    }
}

// prototypeChecksCapability.ts
pub(crate) const CHECKS: Gate = Gate {
    capability: "prototype_checks_v1",
    fields: |spec, _| {
        let mut fields = Vec::new();
        if let Some(root) = spec.get("root") {
            checks_fields(root, "root", &mut fields);
        }
        fields
    },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_checks_v1, so it cannot evaluate input checks at {}{}. Nothing was shown or patched. {}, or remove checks, validateOn, enabledWhen, valid conditions and requireValid guards.",
            device_ios_first(r),
            first(fields),
            more(fields),
            if ios(r) { "Relaunch the app with launchApp prototype: true" } else { UPDATE_PROXY }
        )
    },
};

// prototypeBarScroll.ts
pub(crate) const BAR_SCROLL: Gate = Gate {
    capability: "prototype_bar_scroll_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if ["topAppBar", "bottomNav", "tabBar"].iter().any(|t| is_type(node, t)) {
                for key in ["onScroll", "scroll"] {
                    if node.contains_key(key) {
                        out.push(format!("{path}.{key}"));
                    }
                }
            }
        })
    },
    message: |fields, r| {
        format!(
            "The connected {} renderer does not advertise prototype_bar_scroll_v1 required by {}. Nothing was shown. Update the renderer or remove the bar scroll fields.",
            platform(r),
            first(fields)
        )
    },
};

/// `walkNodes` (`prototypeLinkify.ts`): typed objects reached through node slots.
fn linkify_walk(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                linkify_walk(item, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("text") && object.contains_key("linkify") {
                out.push(format!("{path}.linkify"));
            }
            for key in object.keys() {
                for (node, at) in children_at(object, key, path) {
                    linkify_walk(&Value::Object(node.clone()), &at, out);
                }
            }
        }
        _ => {}
    }
}

// prototypeLinkify.ts
pub(crate) const LINKIFY: Gate = Gate {
    capability: "prototype_linkify_v1",
    fields: |spec, _| {
        let mut fields = Vec::new();
        if let Some(root) = spec.get("root") {
            linkify_walk(root, "root", &mut fields);
        }
        fields
    },
    message: |fields, r| feature_message(fields, r, "prototype_linkify_v1", "linkify the text", "or use static spans instead"),
};

fn run_message(fields: &[String], r: Option<Renderer>, capability: &str, feature: &str, omit: &str) -> String {
    feature_message(fields, r, capability, &format!("run {feature}"), &format!("or {omit}"))
}

// prototypeSharedElement.ts
pub(crate) const REDUCED_MOTION: Gate = Gate {
    capability: "prototype_reduced_motion_v1",
    fields: |spec, _| if spec.get("motion").and_then(Value::as_str) == Some("reduced") { vec!["motion".into()] } else { Vec::new() },
    message: |fields, r| run_message(fields, r, "prototype_reduced_motion_v1", "reduced motion", "use motion: \"none\" or \"standard\""),
};

pub(crate) const SHARED_ELEMENT_V2: Gate = Gate {
    capability: "prototype_shared_element_v2",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("shared") {
                out.push(format!("{path}.shared"));
            }
        })
    },
    message: |fields, r| run_message(fields, r, "prototype_shared_element_v2", "shared element v2", "omit shared"),
};

pub(crate) const SHARED_ELEMENT: Gate = Gate {
    capability: "prototype_shared_element_v1",
    fields: |spec, _| {
        node_fields(spec, |node, path, out| {
            if node.contains_key("sharedKey") {
                out.push(format!("{path}.sharedKey"));
            }
        })
    },
    message: |fields, r| run_message(fields, r, "prototype_shared_element_v1", "the shared element", "omit sharedKey"),
};

fn is_stack_pattern(value: &Value) -> bool {
    value.as_str().is_some_and(|v| matches!(v, "sharedAxisX" | "sharedAxisY" | "fadeThrough" | "zoom"))
}

/// A stack's own transition, then each node's push/replace fields `keep` selects (node actions
/// only: the gates do not scan the root handlers).
fn stack_transition_fields(spec: &Value, own: fn(&Value) -> bool, keep: fn(&Value, &str) -> bool) -> Vec<String> {
    let mut fields = Vec::new();
    for (node, path) in nodes(spec) {
        if is_type(node, "stack") && node.get("transition").is_some_and(own) {
            fields.push(format!("{path}.transition"));
        }
        crate::fields::node_fields(node, &path, false, &mut |value, at, kind| {
            if keep(value, kind) {
                fields.push(at.to_owned());
            }
        });
    }
    fields
}

fn stack_transitions_message(fields: &[String], r: Option<Renderer>) -> String {
    feature_message(
        fields,
        r,
        "prototype_stack_transitions_v1",
        "run the stack transition",
        "or omit transition on stacks and push/replace actions",
    )
}

// prototypeStackTransitions.ts
pub(crate) const STACK_PATTERNS: Gate = Gate {
    capability: "prototype_stack_patterns_v1",
    fields: |spec, _| {
        stack_transition_fields(spec, is_stack_pattern, |value, kind| {
            kind == "stackSource" || (kind == "stackTransition" && is_stack_pattern(value))
        })
    },
    message: |fields, r| {
        stack_transitions_message(fields, r)
            .replace("prototype_stack_transitions_v1", "prototype_stack_patterns_v1")
            .replacen("stack transition at", "stack pattern or source at", 1)
            .replacen(
                "omit transition on stacks and push/replace actions.",
                "omit source on push/replace actions and use platform, slide, fade or none for transitions.",
                1,
            )
    },
};

pub(crate) const STACK_TRANSITIONS: Gate = Gate {
    capability: "prototype_stack_transitions_v1",
    fields: |spec, _| stack_transition_fields(spec, |_| true, |_, kind| kind == "stackTransition"),
    message: stack_transitions_message,
};

// prototypeEmitContext.ts
pub(crate) const EMIT_CONTEXT: Gate = Gate {
    capability: "prototype_emit_context_v1",
    fields: |spec, _| fields_of_kind(spec, "emitContext"),
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_emit_context_v1, so it cannot resolve emit.context at {}{}. Nothing was shown. {}, or omit emit.context.",
            device_android_first(r),
            first(fields),
            more(fields),
            update_android_first(r)
        )
    },
};

fn data_actions_message(fields: &[String], r: Option<Renderer>) -> String {
    feature_message_android(
        fields,
        r,
        "prototype_data_actions_v1",
        "run the setData, appendData, prependData or removeData action",
        "or answer the tap from the host with a /data patch",
    )
}

// prototypeDataActions.ts
pub(crate) const DATA_ACTIONS_V3: Gate = Gate {
    capability: "prototype_data_actions_v3",
    fields: |spec, _| fields_of_kind(spec, "objectData"),
    message: |fields, r| data_actions_message(fields, r).replacen("prototype_data_actions_v1", "prototype_data_actions_v3", 1),
};

pub(crate) const DATA_ACTIONS_V2: Gate = Gate {
    capability: "prototype_data_actions_v2",
    fields: |spec, _| fields_of_kind(spec, "keyedData"),
    message: |fields, r| {
        data_actions_message(fields, r).replacen("prototype_data_actions_v1", "prototype_data_actions_v2", 1).replacen(
            "the setData, appendData, prependData or removeData action",
            "keyed writes or generated value bindings",
            1,
        )
    },
};

pub(crate) const DATA_ACTIONS: Gate =
    Gate { capability: "prototype_data_actions_v1", fields: |spec, _| fields_of_kind(spec, "dataPath"), message: data_actions_message };

// prototypeTimers.ts
pub(crate) const TIMERS: Gate = Gate {
    capability: "prototype_timers_v1",
    fields: |spec, _| {
        let mut fields = fields_of_kind(spec, "timer");
        fields.extend(node_fields(spec, |node, path, out| {
            if node.contains_key("onAppear") {
                out.push(format!("{path}.onAppear"));
            }
        }));
        fields
    },
    message: |fields, r| {
        format!(
            "The connected device does not advertise prototype_timers_v1 required at {}. Nothing was sent. {}, or remove timers.",
            fields.first().map_or("simulate", String::as_str),
            update_android_first(r)
        )
    },
};

// prototypeStorage.ts
pub(crate) const STORAGE: Gate = Gate {
    capability: "prototype_storage_v1",
    fields: |spec, _| if spec.get("storage").is_some() { vec!["storage".into()] } else { Vec::new() },
    message: |fields, r| {
        format!(
            "The {} does not advertise prototype_storage_v1, so it cannot persist the {} block. Nothing was shown or patched. {}, or remove storage and keep the values on the host.",
            device_android_first(r),
            first(fields),
            update_android_first(r)
        )
    },
};
