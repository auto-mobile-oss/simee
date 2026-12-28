//! Imported prototype bundles: `verify` reads a bundle zip as strictly as AutoMobile's readers do
//! and refuses with the same error code (the transport vocabulary of its import corpus). What it
//! accepts is a spec plus the images, fonts and media the spec names, each checked against the
//! manifest. Media (`bundleFormatVersion` 2) is stored, never deflated, and is read in place.
//! The zip layout is parsed by hand: a general zip crate accepts what the corpus refuses.

mod json;
pub(crate) mod manifest;
mod refs;
mod zip;

pub(crate) use refs::{asset_references, image_references};

use crate::asset;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

/// `bundle.json`, `spec.json`, and the images and fonts.
pub const MAX_PLAIN_ENTRIES: usize = 36;
/// The media files a device holds for one prototype.
pub const MAX_MEDIA_ENTRIES: usize = asset::MAX_MEDIA_FILES;
pub const MAX_ENTRIES: usize = MAX_PLAIN_ENTRIES + MAX_MEDIA_ENTRIES;
/// The largest spec a renderer shows (the contract's `prototype_large_budget_v1`).
pub const MAX_SPEC_BYTES: usize = 4_194_304;
pub const MAX_MANIFEST_BYTES: usize = 65_536;
pub(crate) const MAX_IMAGE_BYTES: usize = 4_194_304;
pub(crate) const MAX_FONT_BYTES: usize = 2_097_152;
pub(crate) const MAX_ASSET_TOTAL_BYTES: usize = 16_777_216;
pub(crate) const MAX_ID_UTF16: usize = 256;
/// What everything but media may expand to; media has a total of its own.
pub(crate) const MAX_PLAIN_BYTES: usize = MAX_ASSET_TOTAL_BYTES + MAX_SPEC_BYTES + MAX_MANIFEST_BYTES;
pub(crate) const MAX_MEDIA_TOTAL_BYTES: usize = asset::MAX_MEDIA_TOTAL_BYTES;
pub const MAX_EXPANDED_BYTES: usize = MAX_PLAIN_BYTES + MAX_MEDIA_TOTAL_BYTES;
pub const MAX_COMPRESSED_BYTES: usize = MAX_EXPANDED_BYTES;
pub const MAX_RATIO: usize = 100;
pub(crate) const MAX_JSON_DEPTH: usize = 64;

macro_rules! codes {
    ($($variant:ident = $text:literal),* $(,)?) => {
        /// Why a bundle was refused: the corpus's closed vocabulary, in its order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum BundleCode { $($variant),* }

        impl BundleCode {
            /// Every code, in the corpus's order.
            pub const ALL: &'static [BundleCode] = &[$(BundleCode::$variant),*];

            /// The code as the corpus spells it (`not_a_zip`).
            pub fn as_str(self) -> &'static str {
                match self { $(BundleCode::$variant => $text),* }
            }
        }
    };
}

codes! {
    NotAZip = "not_a_zip",
    EntryNameForbidden = "entry_name_forbidden",
    EntryNotAllowed = "entry_not_allowed",
    DuplicateEntry = "duplicate_entry",
    LinkEntry = "link_entry",
    EncryptedEntry = "encrypted_entry",
    MethodUnsupported = "method_unsupported",
    MultiDisk = "multi_disk",
    Zip64Unsupported = "zip64_unsupported",
    ExtraFieldForbidden = "extra_field_forbidden",
    HeaderMismatch = "header_mismatch",
    TrailingBytes = "trailing_bytes",
    TooManyEntries = "too_many_entries",
    EntryTooLarge = "entry_too_large",
    ArchiveTooLarge = "archive_too_large",
    ExpandedTooLarge = "expanded_too_large",
    RatioExceeded = "ratio_exceeded",
    SizeMismatch = "size_mismatch",
    CrcMismatch = "crc_mismatch",
    Sha256Mismatch = "sha256_mismatch",
    ManifestInvalid = "manifest_invalid",
    SpecShaMismatch = "spec_sha_mismatch",
    SpecInvalidJson = "spec_invalid_json",
    SpecInvalid = "spec_invalid",
    AssetMissing = "asset_missing",
    FontMissing = "font_missing",
    ManifestEntryMissing = "manifest_entry_missing",
    UnreferencedAsset = "unreferenced_asset",
    AssetTypeMismatch = "asset_type_mismatch",
    RequiresInvalid = "requires_invalid",
    CustomShadersUnsupported = "custom_shaders_unsupported",
}

/// A refusal: the code and, where one names it, the entry or id it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleError {
    pub code: BundleCode,
    pub path: Option<String>,
}

impl BundleError {
    pub(crate) fn new(code: BundleCode, path: impl Into<Option<String>>) -> Self {
        BundleError { code, path: path.into() }
    }
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{} ({path})", self.code.as_str()),
            None => f.write_str(self.code.as_str()),
        }
    }
}

impl std::error::Error for BundleError {}

pub(crate) type Result<T> = std::result::Result<T, BundleError>;

/// `Ok` when `condition` holds, else the refusal (`bundleRequire`).
pub(crate) fn require(condition: bool, code: BundleCode, path: Option<&str>) -> Result<()> {
    if condition { Ok(()) } else { Err(BundleError::new(code, path.map(str::to_owned))) }
}

pub(crate) fn fail<T>(code: BundleCode, path: &str) -> Result<T> {
    Err(BundleError::new(code, path.to_owned()))
}

/// One image, font or media file the bundle carries. A stored entry's bytes are the bundle's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleAsset<'a> {
    pub media_type: String,
    pub bytes: Cow<'a, [u8]>,
}

/// A verified bundle. Ids are opaque: they compare as exact UTF-8 strings, never normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle<'a> {
    /// The `spec.json` bytes, as shipped.
    pub spec: Cow<'a, [u8]>,
    pub assets: BTreeMap<String, BundleAsset<'a>>,
    pub fonts: BTreeMap<String, BundleAsset<'a>>,
    /// Video, audio and captions; empty in a version 1 bundle.
    pub media: BTreeMap<String, BundleAsset<'a>>,
    /// The manifest's advisory capability names, sorted and unique.
    pub requires: Vec<String>,
}

/// Lowercase hex SHA-256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Reads and verifies a bundle zip. Refuses with the first problem, in AutoMobile's order.
pub fn verify(bytes: &[u8]) -> std::result::Result<Bundle<'_>, BundleError> {
    let mut files = zip::read(bytes)?;
    let Some(manifest_bytes) = files.get("bundle.json") else {
        return fail(BundleCode::ManifestInvalid, "bundle.json");
    };
    let manifest = manifest::Manifest::parse(manifest_bytes)?;
    let Some(spec) = files.get("spec.json") else {
        return fail(BundleCode::SpecInvalidJson, "spec.json");
    };
    require(sha256_hex(spec) == manifest.spec_sha256, BundleCode::SpecShaMismatch, Some("spec.json"))?;
    let references = refs::References::read(spec)?;
    let assets = asset_map(&manifest.assets, &files, &references.images, BundleCode::AssetMissing)?;
    let fonts = asset_map(&manifest.fonts, &files, &references.fonts, BundleCode::FontMissing)?;
    let media = asset_map(&manifest.media, &files, &references.media, BundleCode::AssetMissing)?;
    let listed: std::collections::BTreeSet<&str> =
        [&manifest.assets, &manifest.fonts, &manifest.media].into_iter().flatten().map(|record| record.file.as_str()).collect();
    for path in files.names() {
        require(path == "bundle.json" || path == "spec.json" || listed.contains(path), BundleCode::ManifestEntryMissing, Some(path))?;
    }
    let spec = files.take("spec.json").unwrap_or_default();
    Ok(Bundle { spec, assets, fonts, media, requires: manifest.requires })
}

fn asset_map<'a>(
    records: &[manifest::Record],
    files: &zip::Files<'a>,
    references: &[String],
    missing: BundleCode,
) -> Result<BTreeMap<String, BundleAsset<'a>>> {
    let referenced: std::collections::BTreeSet<&str> = references.iter().map(String::as_str).collect();
    let mut result = BTreeMap::new();
    for record in records {
        let Some(bytes) = files.get(&record.file) else {
            return fail(BundleCode::ManifestEntryMissing, &record.file);
        };
        require(sha256_hex(bytes) == record.sha256, BundleCode::Sha256Mismatch, Some(&record.file))?;
        require(manifest::type_matches(&record.media_type, bytes), BundleCode::AssetTypeMismatch, Some(&record.file))?;
        require(referenced.contains(record.id.as_str()), BundleCode::UnreferencedAsset, Some(&record.id))?;
        result.insert(record.id.clone(), BundleAsset { media_type: record.media_type.clone(), bytes: bytes.clone() });
    }
    for id in references {
        require(result.contains_key(id), missing, Some(id))?;
    }
    Ok(result)
}
