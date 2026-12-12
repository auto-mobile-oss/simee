//! The on-disk layout of a saved prototype, ported from AutoMobile's `savedPrototypeLayout.ts`: the
//! spec is validated, each asset is checked against the asset caps, and the result is the manifest
//! (`formatVersion` 1, `specFile` `spec.json`, content-addressed `assets/` and `fonts/` files) plus
//! the files to write. Nothing touches the disk here: the store writes `Layout::files` and owns the
//! atomic replace. Custom shader assets are refused as an unsupported media type, as bundle import
//! does.

use crate::bundle::manifest::{extension, file_name, is_media_id, type_matches};
use crate::bundle::sha256_hex;
use crate::json::utf16_len;
use crate::{ValidationOptions, validate_spec};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt;

/// `formatVersion` of the manifest.
pub const FORMAT_VERSION: u32 = 1;
/// The spec's file name inside a saved prototype.
pub const SPEC_FILE: &str = "spec.json";
/// The manifest's file name inside a saved prototype.
pub const MANIFEST_FILE: &str = "manifest.json";
/// Most bytes a spec may take.
pub const MAX_SPEC_BYTES: usize = 1_048_576;
/// Most assets (images and fonts together) one prototype may carry.
pub const MAX_ASSET_COUNT: usize = 32;
/// Most bytes all assets together may take, counting each manifest entry even when bytes repeat.
pub const MAX_ASSET_TOTAL_BYTES: usize = 16_777_216;
/// Longest asset id, in UTF-16 units.
pub const MAX_ASSET_ID_LENGTH: usize = 256;
const MAX_IMAGE_BYTES: usize = 4_194_304;
const MAX_FONT_BYTES: usize = 2_097_152;

/// One asset to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// One manifest entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestAsset {
    pub id: String,
    pub file: String,
    pub sha256: String,
    pub media_type: String,
}

/// `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format_version: u32,
    pub spec_file: String,
    pub assets: Vec<ManifestAsset>,
    pub fonts: Vec<ManifestAsset>,
}

impl Manifest {
    /// The manifest as written: two-space indent and a trailing newline.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// Why a prototype was refused, named as AutoMobile names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    InvalidSpec,
    SpecTooLarge,
    InvalidAssetId,
    DuplicateAssetId,
    UnsupportedMimeType,
    EmptyAsset,
    AssetTooLarge,
    InvalidFont,
    CountLimit,
    TotalLimit,
}

impl Rejection {
    /// The kind as AutoMobile spells it (`SPEC_TOO_LARGE`).
    pub fn as_str(self) -> &'static str {
        match self {
            Rejection::InvalidSpec => "INVALID_SPEC",
            Rejection::SpecTooLarge => "SPEC_TOO_LARGE",
            Rejection::InvalidAssetId => "INVALID_ASSET_ID",
            Rejection::DuplicateAssetId => "DUPLICATE_ASSET_ID",
            Rejection::UnsupportedMimeType => "UNSUPPORTED_MIME_TYPE",
            Rejection::EmptyAsset => "EMPTY_ASSET",
            Rejection::AssetTooLarge => "ASSET_TOO_LARGE",
            Rejection::InvalidFont => "INVALID_FONT",
            Rejection::CountLimit => "COUNT_LIMIT",
            Rejection::TotalLimit => "TOTAL_LIMIT",
        }
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Saved prototype rejected: {}.", self.as_str())
    }
}

impl std::error::Error for Rejection {}

/// A prototype ready to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub manifest: Manifest,
    /// Relative path and bytes: each distinct asset file once in first-use order, then `spec.json`,
    /// then `manifest.json` last, so a partial write never has a manifest naming missing files.
    pub files: Vec<(String, Vec<u8>)>,
}

/// The path of an asset inside a saved prototype, or `None` for a media type with no extension.
pub fn asset_path(media_type: &str, sha256: &str) -> Option<String> {
    extension(media_type).map(|_| file_name(media_type, sha256))
}

fn is_font(media_type: &str) -> bool {
    media_type.starts_with("font/")
}

fn check_asset(asset: &Asset) -> Result<(), Rejection> {
    let id_length = utf16_len(&asset.id);
    if id_length == 0 || id_length > MAX_ASSET_ID_LENGTH || is_media_id(&asset.id) {
        return Err(Rejection::InvalidAssetId);
    }
    if extension(&asset.media_type).is_none() {
        return Err(Rejection::UnsupportedMimeType);
    }
    if asset.bytes.is_empty() {
        return Err(Rejection::EmptyAsset);
    }
    let font = is_font(&asset.media_type);
    if asset.bytes.len() > if font { MAX_FONT_BYTES } else { MAX_IMAGE_BYTES } {
        return Err(Rejection::AssetTooLarge);
    }
    if font && !type_matches(&asset.media_type, &asset.bytes) {
        return Err(Rejection::InvalidFont);
    }
    Ok(())
}

fn check(spec_json: &str, assets: &[Asset]) -> Result<(), Rejection> {
    if spec_json.len() > MAX_SPEC_BYTES {
        return Err(Rejection::SpecTooLarge);
    }
    if validate_spec(spec_json, &ValidationOptions::default()).is_err() {
        return Err(Rejection::InvalidSpec);
    }
    if assets.len() > MAX_ASSET_COUNT {
        return Err(Rejection::CountLimit);
    }
    let mut ids = BTreeSet::new();
    let mut total = 0usize;
    for asset in assets {
        check_asset(asset)?;
        if !ids.insert(asset.id.as_str()) {
            return Err(Rejection::DuplicateAssetId);
        }
        total += asset.bytes.len();
    }
    if total > MAX_ASSET_TOTAL_BYTES { Err(Rejection::TotalLimit) } else { Ok(()) }
}

/// Validates the spec and the assets and lays them out. The spec is kept byte for byte.
pub fn plan(spec_json: &str, assets: &[Asset]) -> Result<Layout, Rejection> {
    check(spec_json, assets)?;
    let mut manifest = Manifest { format_version: FORMAT_VERSION, spec_file: SPEC_FILE.to_owned(), assets: Vec::new(), fonts: Vec::new() };
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for asset in assets {
        let sha256 = sha256_hex(&asset.bytes);
        let file = file_name(&asset.media_type, &sha256);
        if !files.iter().any(|(path, _)| *path == file) {
            files.push((file.clone(), asset.bytes.clone()));
        }
        let entry = ManifestAsset { id: asset.id.clone(), file, sha256, media_type: asset.media_type.clone() };
        if is_font(&asset.media_type) { manifest.fonts.push(entry) } else { manifest.assets.push(entry) }
    }
    files.push((SPEC_FILE.to_owned(), spec_json.as_bytes().to_vec()));
    files.push((MANIFEST_FILE.to_owned(), manifest.to_json().into_bytes()));
    Ok(Layout { manifest, files })
}
