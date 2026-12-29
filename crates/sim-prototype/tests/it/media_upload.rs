//! AutoMobile's chunked media cases (`ondevice/test/fixtures/prototype-media-transport`), which the Kotlin and
//! Swift receivers replay too, on what the host checks an upload with before it sends it.

use serde_json::Value;
use sha2::{Digest as _, Sha256};
use simee_prototype::asset;
use simee_prototype::media_upload::{self as media, Outgoing, Refusal, Refused, signature_matches};
use std::path::Path;

/// The JSON at `file`, from this crate's directory. Written out whole: `scripts/ci-scope.py` reads the paths.
fn json(file: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    serde_json::from_str(&std::fs::read_to_string(path).expect("the file")).expect("JSON")
}

fn cases(key: &str) -> Vec<Value> {
    json("../../ondevice/test/fixtures/prototype-media-transport/cases.json")[key].as_array().expect("cases").clone()
}

fn text<'a>(case: &'a Value, key: &str) -> &'a str {
    case[key].as_str().unwrap_or_else(|| panic!("{key} of {case}"))
}

fn hex(digits: &str) -> Vec<u8> {
    let nibbles: Vec<u8> = digits.chars().map(|c| u8::try_from(c.to_digit(16).expect("hex")).expect("a nibble")).collect();
    nibbles.chunks(2).map(|pair| (pair[0] << 4) | pair[1]).collect()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn code<T: std::fmt::Debug>(result: Result<T, Refused>) -> Option<&'static str> {
    result.err().map(|refused| refused.code.code())
}

#[test]
fn the_refusals_are_the_shared_vocabulary() {
    let codes: Vec<&str> = Refusal::ALL.iter().map(|r| r.code()).collect();
    assert_eq!(serde_json::json!(codes), Value::Array(cases("rejectionCodes")));
    assert!(Refusal::ALL.iter().all(|r| Refusal::from_code(r.code()) == Some(*r)));
    assert_eq!(Refusal::from_code("disk_on_fire"), None);
}

#[test]
fn the_limits_are_the_contracts() {
    let limits = &json("../../ondevice/schemas/prototype-asset-contract.json")["media"]["limits"];
    assert_eq!(limits["MAX_PROTOTYPE_MEDIA_ASSET_BYTES"], media::MAX_MEDIA_BYTES);
    assert_eq!(limits["MAX_PROTOTYPE_VTT_ASSET_BYTES"], media::MAX_CAPTION_BYTES);
    assert_eq!(limits["MAX_PROTOTYPE_MEDIA_ASSET_COUNT"], media::MAX_COUNT);
    assert_eq!(limits["MAX_PROTOTYPE_MEDIA_ASSET_TOTAL_BYTES"], media::MAX_TOTAL_BYTES);
    assert_eq!(limits["MAX_PROTOTYPE_MEDIA_CHUNK_BYTES"], asset::CHUNK_BYTES);
}

#[test]
fn a_signature_decides_the_type() {
    for case in cases("signatures") {
        let bytes = hex(text(&case, "hex"));
        let head = &bytes[..bytes.len().min(media::HEAD_BYTES)];
        assert_eq!(signature_matches(text(&case, "mimeType"), head), case["matches"], "{}", case["name"]);
    }
}

#[test]
fn a_begin_is_refused_for_the_shared_reason() {
    for case in cases("begins") {
        let size = case["size"].as_u64().expect("size");
        let begun = Outgoing::begin(text(&case, "id"), text(&case, "mimeType"), size, text(&case, "sha256"));
        assert_eq!(code(begun), case["problem"].as_str(), "{}", case["name"]);
    }
}

#[test]
fn a_stream_ends_as_the_shared_case_says() {
    for case in cases("streams") {
        let content = hex(text(&case, "contentHex"));
        let digest = case["sha256"].as_str().map_or_else(|| sha256(&content), str::to_owned);
        let mut upload = Outgoing::begin("a", text(&case, "mimeType"), content.len() as u64, &digest).expect("begun");
        let sent = case["chunks"]
            .as_array()
            .expect("chunks")
            .iter()
            .try_for_each(|c| upload.chunk(c["offset"].as_u64().expect("offset"), &hex(text(c, "hex"))));
        let ended = code(sent.and_then(|()| upload.finish())).unwrap_or("stored");
        assert_eq!(ended, case["expect"], "{}", case["name"]);
    }
}

#[test]
fn a_chunk_over_the_limit_and_one_past_the_end_are_refused() {
    let mut clip = b"\0\0\0\x18ftypisom".to_vec();
    clip.resize(asset::CHUNK_BYTES + 1, 7);
    let begin = |size: usize| Outgoing::begin("a", "video/mp4", size as u64, &sha256(&clip)).expect("begun");
    assert_eq!(code(begin(clip.len()).chunk(0, &clip)), Some("chunk_too_large"));
    assert_eq!(code(begin(20).chunk(0, &clip[..21])), Some("overflow"));
    let mut whole = begin(clip.len());
    whole.chunk(0, &clip[..asset::CHUNK_BYTES]).expect("the first");
    whole.chunk(asset::CHUNK_BYTES as u64, &clip[asset::CHUNK_BYTES..]).expect("the last");
    whole.finish().expect("the file");
}
