//! The saved-prototype layout against AutoMobile's shared fixture (`testdata/prototype-saved-layout`):
//! the manifest and file list come out byte for byte, and each cap is rejected with its kind.

use base64::Engine as _;
use serde_json::Value;
use simee_prototype::saved::{Asset, Layout, MANIFEST_FILE, Rejection, SPEC_FILE, asset_path, plan};
use std::path::Path;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-saved-layout/layout.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

/// The fixture's `expected.manifest` as written in the file (key order kept), dedented to the top level.
fn expected_manifest_text() -> String {
    #[derive(serde::Deserialize)]
    struct Expected<'a> {
        #[serde(borrow)]
        manifest: &'a serde_json::value::RawValue,
    }
    #[derive(serde::Deserialize)]
    struct Fixture<'a> {
        #[serde(borrow)]
        expected: Expected<'a>,
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-saved-layout/layout.json");
    let text = std::fs::read_to_string(path).expect("fixture");
    let fixture: Fixture = serde_json::from_str(&text).expect("fixture JSON");
    let lines: Vec<&str> = fixture.expected.manifest.get().lines().collect();
    let dedented: Vec<&str> =
        lines.iter().enumerate().map(|(i, l)| if i == 0 { *l } else { l.strip_prefix("    ").unwrap_or(l) }).collect();
    dedented.join("\n") + "\n"
}

fn spec() -> String {
    fixture()["specJson"].as_str().expect("specJson").to_owned()
}

fn assets() -> Vec<Asset> {
    fixture()["assets"]
        .as_array()
        .expect("assets")
        .iter()
        .map(|a| Asset {
            id: a["id"].as_str().expect("id").to_owned(),
            media_type: a["mediaType"].as_str().expect("mediaType").to_owned(),
            bytes: base64::engine::general_purpose::STANDARD.decode(a["base64"].as_str().expect("base64")).expect("base64"),
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn asset(id: &str, media_type: &str, bytes: Vec<u8>) -> Asset {
    Asset { id: id.to_owned(), media_type: media_type.to_owned(), bytes }
}

fn font(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    bytes[..4].copy_from_slice(&[0, 1, 0, 0]);
    bytes
}

fn refusal(spec: &str, assets: &[Asset]) -> Rejection {
    plan(spec, assets).expect_err("expected a refusal")
}

fn written(layout: &Layout<'_>, path: &str) -> Vec<u8> {
    layout.files.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("no {path}")).1.to_vec()
}

#[test]
fn fixture_manifest_and_files_match_byte_for_byte() {
    let document = fixture();
    let (text, list) = (spec(), assets());
    let layout = plan(&text, &list).expect("layout");
    let expected = &document["expected"];
    assert_eq!(serde_json::to_value(&layout.manifest).expect("manifest"), expected["manifest"]);
    assert_eq!(layout.manifest.to_json(), expected_manifest_text(), "key order and layout as AutoMobile serializes it");

    let hashes = expected["files"].as_object().expect("files");
    let paths: Vec<&str> = layout.files.iter().map(|(p, _)| p.as_str()).collect();
    let mut want: Vec<&str> = hashes.keys().map(String::as_str).collect();
    want.extend([SPEC_FILE, MANIFEST_FILE]);
    assert_eq!(paths, want, "asset files deduplicated in first-use order, then spec, then manifest last");
    for (file, hash) in hashes {
        assert_eq!(sha256_hex(&written(&layout, file)), hash.as_str().expect("hash"));
    }
    assert_eq!(written(&layout, SPEC_FILE), spec().into_bytes());
    assert_eq!(written(&layout, MANIFEST_FILE), layout.manifest.to_json().into_bytes());
    let first = &layout.manifest.assets[0];
    assert_eq!(asset_path("image/png", &first.sha256), Some(first.file.clone()));
    assert_eq!(asset_path("image/gif", &first.sha256), None);
}

#[test]
fn empty_assets_keep_spec_whitespace_and_empty_manifest_lists() {
    let text = format!(" {}\n", spec());
    let layout = plan(&text, &[]).expect("layout");
    assert_eq!(written(&layout, SPEC_FILE), text.as_bytes());
    let manifest = String::from_utf8(written(&layout, MANIFEST_FILE)).expect("utf8");
    assert_eq!(manifest, "{\n  \"formatVersion\": 1,\n  \"specFile\": \"spec.json\",\n  \"assets\": [],\n  \"fonts\": []\n}\n");
}

#[test]
fn spec_refusals() {
    assert_eq!(refusal("{}", &[]), Rejection::InvalidSpec);
    assert_eq!(refusal(&" ".repeat(4_194_305), &[]), Rejection::SpecTooLarge);
    assert!(plan(&format!("{}{}", spec(), " ".repeat(4_194_304 - spec().len())), &[]).is_ok(), "the spec cap is inclusive");
}

#[test]
fn asset_refusals() {
    let image = assets().remove(0);
    let with = |change: &dyn Fn(&mut Vec<Asset>)| {
        let mut list = assets();
        change(&mut list);
        refusal(&spec(), &list)
    };
    assert_eq!(with(&|a| a[0].id = String::new()), Rejection::InvalidAssetId);
    assert_eq!(with(&|a| a[0].id = "a".repeat(257)), Rejection::InvalidAssetId);
    assert_eq!(with(&|a| a[0].id = "media:x".to_owned()), Rejection::InvalidAssetId);
    assert_eq!(with(&|a| a[2].id = a[0].id.clone()), Rejection::DuplicateAssetId);
    assert_eq!(with(&|a| a[0].media_type = "image/gif".to_owned()), Rejection::UnsupportedMimeType);
    assert_eq!(with(&|a| a[0].media_type = "application/vnd.automobile.agsl".to_owned()), Rejection::UnsupportedMimeType);
    assert_eq!(with(&|a| a[0].bytes.clear()), Rejection::EmptyAsset);
    assert_eq!(refusal(&spec(), &[asset("large", "image/png", vec![0; 4_194_305])]), Rejection::AssetTooLarge);
    assert_eq!(refusal(&spec(), &[asset("large", "font/ttf", font(2_097_153))]), Rejection::AssetTooLarge);
    assert_eq!(refusal(&spec(), &[asset("f", "font/ttf", vec![1, 2, 3])]), Rejection::InvalidFont);
    assert_eq!(refusal(&spec(), &[asset("f", "font/ttf", b"OTTO".to_vec())]), Rejection::InvalidFont);
    let many: Vec<Asset> = (0..33).map(|i| Asset { id: i.to_string(), ..image.clone() }).collect();
    assert_eq!(refusal(&spec(), &many), Rejection::CountLimit);
    let big: Vec<Asset> = (0..5).map(|i| asset(&i.to_string(), "image/png", vec![0; 4_194_304])).collect();
    assert_eq!(refusal(&spec(), &big), Rejection::TotalLimit);
}

#[test]
fn caps_are_inclusive() {
    let image = assets().remove(0);
    let long: Vec<Asset> = (0..32).map(|i| Asset { id: format!("{i:a>256}"), ..image.clone() }).collect();
    assert!(plan(&spec(), &long).is_ok(), "32 assets with 256-character ids");
    assert!(plan(&spec(), &[asset("i", "image/png", vec![0; 4_194_304])]).is_ok());
    assert!(plan(&spec(), &[asset("f", "font/ttf", font(2_097_152))]).is_ok());
    assert!(plan(&spec(), &[asset("f", "font/otf", b"OTTO".to_vec())]).is_ok());
    // Four 4 MiB entries reach the total exactly, and identical bytes still count once per entry.
    let four: Vec<Asset> = (0..4).map(|i| asset(&i.to_string(), "image/png", vec![0; 4_194_304])).collect();
    let text = spec();
    let layout = plan(&text, &four).expect("layout");
    assert_eq!(layout.manifest.assets.len(), 4);
    assert_eq!(layout.files.len(), 3, "one asset file, spec and manifest");
}

const CLIP_SPEC: &str = r#"{"id":"clip-demo","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},"root":{"type":"videoPlayer","id":"player","source":{"asset":"clip"}}}"#;

fn mp4(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    bytes[4..12].copy_from_slice(b"ftypisom");
    bytes
}

#[test]
fn media_and_a_spec_over_1_mib_are_laid_out_as_version_2() {
    let text = format!("{CLIP_SPEC}{}", " ".repeat(1_048_577));
    let list = [asset("clip", "video/mp4", mp4(24)), asset("words", "text/vtt", b"WEBVTT\n".to_vec())];
    let layout = plan(&text, &list).expect("layout");
    assert_eq!(layout.manifest.format_version, 2);
    assert!(layout.manifest.assets.is_empty() && layout.manifest.fonts.is_empty());
    let clip = &layout.manifest.media[0];
    assert_eq!(clip.file, format!("media/{}.mp4", sha256_hex(&mp4(24))));
    assert_eq!(written(&layout, &clip.file), mp4(24));
    assert_eq!(written(&layout, SPEC_FILE), text.as_bytes());
    let manifest: Value = serde_json::from_slice(&written(&layout, MANIFEST_FILE)).expect("JSON");
    assert_eq!(manifest["formatVersion"], 2);
    assert_eq!(manifest["media"][1]["mediaType"], "text/vtt");
}

#[test]
fn media_has_caps_of_its_own() {
    let refused = |list: &[Asset]| refusal(CLIP_SPEC, list);
    assert_eq!(refused(&[asset("clip", "video/mp4", b"not a video".to_vec())]), Rejection::UnsupportedMimeType);
    assert_eq!(refused(&[asset("clip", "text/vtt", b"WEBVTT\n\xff".to_vec())]), Rejection::UnsupportedMimeType);
    assert_eq!(refused(&[asset("clip", "video/mp4", mp4(67_108_865))]), Rejection::AssetTooLarge);
    let mut captions = vec![b'\n'; 262_145];
    captions[..6].copy_from_slice(b"WEBVTT");
    assert_eq!(refused(&[asset("clip", "text/vtt", captions)]), Rejection::AssetTooLarge);
    let clips = |count: usize| (0..count).map(|i| asset(&i.to_string(), "video/mp4", mp4(24))).collect::<Vec<_>>();
    assert_eq!(refused(&clips(17)), Rejection::CountLimit);
    // Sixteen media files leave the 32 images and fonts their room.
    let image = assets().remove(0);
    let mut full = clips(16);
    full.extend((16..48).map(|i| Asset { id: i.to_string(), ..image.clone() }));
    assert!(plan(CLIP_SPEC, &full).is_ok());
}

#[test]
fn rejection_kinds_are_automobile_names() {
    assert_eq!(Rejection::TotalLimit.as_str(), "TOTAL_LIMIT");
    assert_eq!(Rejection::InvalidSpec.to_string(), "Saved prototype rejected: INVALID_SPEC.");
}
