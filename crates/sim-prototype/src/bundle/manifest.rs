//! `bundle.json`: the spec's hash, the images and fonts (each with an id, a content-addressed file
//! name, a hash and a media type) and the advisory capability names. `bundleFormatVersion` is 1, or
//! 2 when the bundle carries media: then, and only then, a non-empty `media` list of the same records.

use super::json;
use super::{BundleCode as C, BundleError, MAX_ID_UTF16, Result, fail, require};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub(crate) const SHADER_MEDIA_TYPE: &str = "application/vnd.automobile.agsl";
const MEDIA_ID_PREFIX: &str = "media:";

pub(super) struct Record {
    pub id: String,
    pub file: String,
    pub sha256: String,
    pub media_type: String,
}

pub(super) struct Manifest {
    pub spec_sha256: String,
    pub assets: Vec<Record>,
    pub fonts: Vec<Record>,
    pub media: Vec<Record>,
    pub requires: Vec<String>,
}

pub(crate) fn extension(media_type: &str) -> Option<&'static str> {
    Some(match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "font/ttf" => "ttf",
        "font/otf" => "otf",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mp4" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "text/vtt" => "vtt",
        _ => return None,
    })
}

/// The folder a file of `media_type` lives in, in a bundle and in a saved prototype.
pub(crate) fn folder(media_type: &str) -> &'static str {
    if crate::asset::media_cap(media_type).is_some() {
        "media"
    } else if media_type.starts_with("font/") {
        "fonts"
    } else {
        "assets"
    }
}

pub(crate) fn is_media_id(id: &str) -> bool {
    id.starts_with(MEDIA_ID_PREFIX)
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && crate::json::utf16_len(id) <= MAX_ID_UTF16 && !is_media_id(id)
}

fn exact_keys(fields: &Map<String, Value>, keys: &[&str]) -> bool {
    fields.len() == keys.len() && keys.iter().all(|key| fields.contains_key(*key))
}

fn invalid() -> BundleError {
    BundleError::new(C::ManifestInvalid, "bundle.json".to_owned())
}

impl Manifest {
    pub(super) fn parse(bytes: &[u8]) -> Result<Manifest> {
        let document = json::parse(bytes, C::ManifestInvalid, "bundle.json", None)?;
        let fields = document.value.as_object().ok_or_else(invalid)?;
        let keys = ["bundleFormatVersion", "specSha256", "assets", "fonts", "requires", "media"];
        let with_media = match fields.get("bundleFormatVersion").and_then(Value::as_f64) {
            Some(1.0) => false,
            Some(2.0) => true,
            _ => return Err(invalid()),
        };
        if !exact_keys(fields, if with_media { &keys } else { &keys[..5] }) {
            return Err(invalid());
        }
        let spec_sha256 = fields["specSha256"].as_str().filter(|hash| valid_hash(hash)).ok_or_else(invalid)?.to_owned();
        let (Some(images), Some(fonts)) = (fields["assets"].as_array(), fields["fonts"].as_array()) else {
            return Err(invalid());
        };
        let media = match fields.get("media") {
            Some(list) => list.as_array().filter(|list| !list.is_empty()).ok_or_else(invalid)?.as_slice(),
            None => &[],
        };
        let assets = images.iter().map(|value| record(value, false)).collect::<Result<Vec<_>>>()?;
        let fonts = fonts.iter().map(|value| record(value, false)).collect::<Result<Vec<_>>>()?;
        let media = media.iter().map(|value| record(value, true)).collect::<Result<Vec<_>>>()?;
        let Some(required) = fields["requires"].as_array() else {
            return fail(C::RequiresInvalid, "bundle.json");
        };
        let mut requires: Vec<String> = Vec::new();
        for item in required {
            let name = item.as_str().filter(|name| valid_capability(name));
            // Sorted and unique: each name is greater than the one before.
            match name {
                Some(name) if requires.last().is_none_or(|last| last.as_str() < name) => requires.push(name.to_owned()),
                _ => return fail(C::RequiresInvalid, "bundle.json"),
            }
        }
        let mut ids = BTreeSet::new();
        for (records, group) in [(&assets, "assets"), (&fonts, "fonts"), (&media, "media")] {
            for record in records {
                require(ids.insert(record.id.as_str()), C::ManifestInvalid, Some(&record.id))?;
                require(folder(&record.media_type) == group, C::ManifestInvalid, Some(&record.file))?;
                require(record.file == file_name(&record.media_type, &record.sha256), C::ManifestInvalid, Some(&record.file))?;
            }
        }
        Ok(Manifest { spec_sha256, assets, fonts, media, requires })
    }
}

/// `^[a-z][A-Za-z0-9_]*$`.
fn valid_capability(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase()) && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// One record; `media` says which kind of type its list holds.
fn record(value: &Value, media: bool) -> Result<Record> {
    if value.get("mediaType").and_then(Value::as_str) == Some(SHADER_MEDIA_TYPE) {
        return fail(C::CustomShadersUnsupported, "bundle.json");
    }
    let fields = value.as_object().filter(|fields| exact_keys(fields, &["id", "file", "sha256", "mediaType"])).ok_or_else(invalid)?;
    let text = |key: &str| fields[key].as_str();
    match (text("id"), text("file"), text("sha256"), text("mediaType")) {
        (Some(id), Some(file), Some(sha256), Some(media_type))
            if valid_id(id) && valid_hash(sha256) && extension(media_type).is_some() && (folder(media_type) == "media") == media =>
        {
            Ok(Record { id: id.to_owned(), file: file.to_owned(), sha256: sha256.to_owned(), media_type: media_type.to_owned() })
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn file_name(media_type: &str, hash: &str) -> String {
    format!("{}/{hash}.{}", folder(media_type), extension(media_type).unwrap_or_default())
}

/// Whether `bytes` are what `media_type` says.
pub(crate) fn type_matches(media_type: &str, bytes: &[u8]) -> bool {
    match media_type {
        "image/png" => bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]),
        "image/jpeg" => bytes.starts_with(&[255, 216, 255]),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "font/ttf" => bytes.starts_with(&[0, 1, 0, 0]) || bytes.starts_with(b"true"),
        "font/otf" => bytes.starts_with(b"OTTO"),
        _ => crate::asset::media_matches(media_type, bytes),
    }
}
