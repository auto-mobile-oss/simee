//! The spec's side of a bundle: it must be a valid spec, free of custom shaders, and the images,
//! fonts and media it names are the ones the bundle must carry. References are collected from the
//! authored tree (the root, its `child`, `children` and `screens`), the share arguments, the upload
//! bodies of request actions, and the declared media players with the queues they point at, never
//! from other data or unused components. A video's poster and a queue item's artwork are images.

use super::json;
use super::manifest::is_media_id;
use super::{BundleCode as C, Result, fail};
use crate::platform_blocks::data_path_pointer;
use crate::pointer::resolve_pointer;
use crate::{ValidationOptions, validate_spec};
use serde_json::{Map, Value};

#[derive(Default)]
pub(super) struct References {
    pub images: Vec<String>,
    pub fonts: Vec<String>,
    pub media: Vec<String>,
}

/// An id with a `{placeholder}` is a template, not an asset.
fn has_placeholder(id: &str) -> bool {
    id.match_indices('{').any(|(open, _)| {
        let rest = &id[open + 1..];
        rest.find(['{', '}']).is_some_and(|close| close > 0 && rest[close..].starts_with('}'))
    })
}

/// The images `spec` names in its tree, its share arguments, its uploads and its players.
pub(crate) fn image_references(spec: &Value) -> Vec<String> {
    References::of(spec).images
}

/// The images, fonts and media files `spec` names.
pub(crate) fn asset_references(spec: &Value) -> Vec<String> {
    let references = References::of(spec);
    let mut all = references.images;
    all.extend(references.fonts);
    all.extend(references.media);
    dedupe(&mut all);
    all
}

impl References {
    pub(super) fn read(spec: &[u8]) -> Result<References> {
        let document = json::parse(spec, C::SpecInvalidJson, "spec.json", Some(C::SpecInvalid))?;
        let value = &document.value;
        if uses_custom_shaders(value) {
            return fail(C::CustomShadersUnsupported, "spec.json");
        }
        // The format takes the largest runtime budget; the importing runtime then applies its own.
        let options = ValidationOptions { library: true, large_budget: true, ..ValidationOptions::default() };
        if validate_spec(&document.text, &options).is_err() {
            return fail(C::SpecInvalid, "spec.json");
        }
        Ok(References::of(value))
    }

    fn of(value: &Value) -> References {
        let mut references = References::default();
        if let Some(root) = value.get("root") {
            references.collect(root);
        }
        references.images.extend(share_assets(value));
        collect_requests(value, &mut references);
        references.players(value);
        dedupe(&mut references.images);
        dedupe(&mut references.fonts);
        dedupe(&mut references.media);
        references
    }

    fn image(&mut self, slot: Option<&Value>) {
        match slot {
            Some(Value::String(id)) => {
                if !is_media_id(id) && !has_placeholder(id) {
                    self.images.push(id.clone());
                }
            }
            Some(Value::Object(pair)) => {
                self.image(pair.get("light"));
                self.image(pair.get("dark"));
            }
            _ => {}
        }
    }

    fn font(&mut self, style: Option<&Value>) {
        if let Some(id) = style.and_then(|s| s.get("fontFamily")).and_then(|f| f.get("asset")).and_then(Value::as_str) {
            self.fonts.push(id.to_owned());
        }
    }

    /// A media source's `asset`; a `url`, a `sample` or a `data` pointer names no file.
    fn source(&mut self, source: Option<&Value>) {
        if let Some(id) = source.and_then(|s| s.get("asset")).and_then(Value::as_str)
            && !is_media_id(id)
            && !has_placeholder(id)
        {
            self.media.push(id.to_owned());
        }
    }

    /// `media.players`: each player's `source`, or its `queue`'s items in `/data`.
    fn players(&mut self, spec: &Value) {
        let players = spec.get("media").and_then(|m| m.get("players")).and_then(Value::as_object);
        for player in players.into_iter().flat_map(Map::values) {
            self.source(player.get("source"));
            let queue = data_path_pointer(player.get("queue")).and_then(|p| resolve_pointer(spec.get("data")?, p));
            for item in array(queue) {
                self.source(item.get("source"));
                self.image(item.get("artwork"));
            }
        }
    }

    fn collect(&mut self, node: &Value) {
        let Some(fields) = node.as_object() else { return };
        match fields.get("type").and_then(Value::as_str) {
            Some("image") => {
                self.image(fields.get("asset"));
                self.image(fields.get("placeholder").and_then(|p| p.get("asset")));
                self.image(fields.get("error").and_then(|e| e.get("asset")));
            }
            Some("videoPlayer") => {
                self.image(fields.get("poster"));
                self.source(fields.get("source"));
                for caption in array(fields.get("captions")) {
                    self.source(caption.get("source"));
                }
            }
            _ => {}
        }
        if let Some(id) = marker_asset(fields) {
            self.images.push(id.to_owned());
        }
        for item in array(fields.get("items")) {
            self.image(item.get("image"));
        }
        self.font(fields.get("style"));
        for entry in array(fields.get("styleWhen")) {
            self.font(entry.get("style"));
        }
        for span in array(fields.get("spans")) {
            self.font(span.get("style"));
        }
        if let Some(child) = fields.get("child") {
            self.collect(child);
        }
        if let Some(accessory) = crate::accessory::drawn(fields) {
            self.collect(accessory);
        }
        for child in array(fields.get("children")) {
            self.collect(child);
        }
        if let Some(screens) = fields.get("screens").and_then(Value::as_object) {
            for screen in screens.values() {
                self.collect(screen);
            }
        }
    }
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn dedupe(ids: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
}

/// A `map` node's `markers.icon.asset`, unless it is a per-marker template.
fn marker_asset(node: &Map<String, Value>) -> Option<&str> {
    if node.get("type").and_then(Value::as_str) != Some("map") {
        return None;
    }
    let id = node.get("markers")?.get("icon")?.get("asset")?.as_str()?;
    (!has_placeholder(id)).then_some(id)
}

fn uses_custom_shaders(spec: &Value) -> bool {
    const SHADERS: &str = "prototype_custom_shaders_v1";
    let needs = |spec: &Value| crate::capability::gate_capabilities(spec, None).iter().any(|name| name == SHADERS);
    if needs(spec) {
        return true;
    }
    let components = spec.get("components").and_then(Value::as_object);
    components
        .into_iter()
        .flat_map(Map::values)
        .any(|component| component.get("root").is_some_and(|root| needs(&serde_json::json!({ "root": root }))))
}

/// Asset ids a `share.open` platform call names in `images` and `files`.
fn share_assets(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().flat_map(share_assets).collect(),
        Value::Object(fields) => {
            if fields.len() == 1 && fields.contains_key("value") {
                return Vec::new();
            }
            let mut found = Vec::new();
            let is = |key: &str, text: &str| fields.get(key).and_then(Value::as_str) == Some(text);
            if is("type", "platform") && is("call", "share.open") {
                for name in ["images", "files"] {
                    let entries = fields.get("args").and_then(|a| a.get(name)).and_then(|v| v.get("value"));
                    for entry in array(entries) {
                        let id = entry.as_str().or_else(|| entry.get("asset").and_then(Value::as_str));
                        found.extend(id.map(str::to_owned));
                    }
                }
            }
            for (key, child) in fields {
                if !matches!(key.as_str(), "payload" | "repeat" | "data" | "state") {
                    found.extend(share_assets(child));
                }
            }
            found
        }
        _ => Vec::new(),
    }
}

/// Uploads of `request` actions: `body.file.asset` and each `body.multipart[].file.asset`.
fn collect_requests(value: &Value, references: &mut References) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_requests(item, references)),
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) == Some("request")
                && let Some(body) = fields.get("body").and_then(Value::as_object)
            {
                references.image(body.get("file").and_then(|f| f.get("asset")));
                match body.get("multipart") {
                    Some(Value::Array(parts)) => parts.iter().for_each(|p| references.image(p.get("file").and_then(|f| f.get("asset")))),
                    Some(other) => references.image(other.get("file").and_then(|f| f.get("asset"))),
                    None => {}
                }
            }
            fields.values().for_each(|child| collect_requests(child, references));
        }
        _ => {}
    }
}
