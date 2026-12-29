//! AutoMobile's bundle import corpus (`ondevice/test/fixtures/prototype-bundle`): every accept case
//! is accepted, every reject refused with its exact code (and path, where the case names one), and
//! every fuzz case agrees with the TypeScript verdict recorded beside it. Each shard reads the cases
//! whose index falls in it, so nextest runs them side by side and none comes near a second. A large
//! case is a recipe the test builds its zip from (`scripts/bundle-media-corpus.py` writes them).

use base64::Engine as _;
use serde_json::Value;
use simee_prototype::bundle::{self, BundleCode, verify};
use std::borrow::Cow;
use std::path::Path;

const SHARDS: usize = 6;

fn document(file: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-bundle").join(file);
    serde_json::from_str(&std::fs::read_to_string(&path).expect("corpus file")).expect("corpus JSON")
}

fn cases(file: &str) -> Vec<Value> {
    match document(file)["cases"].take() {
        Value::Array(cases) => cases,
        other => panic!("cases is not an array: {other}"),
    }
}

/// Runs the cases of `file` that belong to `shard`; returns how many there were.
fn check(file: &str, shard: usize) -> usize {
    let mut seen = 0;
    for case in cases(file).iter().enumerate().filter(|(index, _)| index % SHARDS == shard).map(|(_, case)| case) {
        let name = case["name"].as_str().expect("name");
        let bytes = archive(case);
        let result = verify(&bytes);
        match case["expect"].as_str().expect("expect") {
            "accept" => {
                if let Err(error) = &result {
                    panic!("{file} {name}: expected accept, refused with {error}");
                }
            }
            "reject" => {
                let error = result.expect_err(&format!("{file} {name}: expected a refusal"));
                let code = case["code"].as_str().expect("code");
                assert_eq!(error.code.as_str(), code, "{file} {name}: {error}");
                if let Some(path) = case.get("path").and_then(Value::as_str) {
                    assert_eq!(error.path.as_deref(), Some(path), "{file} {name}: path");
                }
            }
            other => panic!("{file} {name}: unknown expectation {other}"),
        }
        seen += 1;
    }
    seen
}

macro_rules! shards {
    ($($shard:literal => $corpus:ident, $fuzz:ident;)*) => {$(
        #[test]
        fn $corpus() {
            assert!(check("corpus.json", $shard) > 0);
        }

        #[test]
        fn $fuzz() {
            assert!(check("fuzz-corpus.json", $shard) > 0);
        }
    )*};
}

shards! {
    0 => bundle_corpus_shard_0, bundle_fuzz_shard_0;
    1 => bundle_corpus_shard_1, bundle_fuzz_shard_1;
    2 => bundle_corpus_shard_2, bundle_fuzz_shard_2;
    3 => bundle_corpus_shard_3, bundle_fuzz_shard_3;
    4 => bundle_corpus_shard_4, bundle_fuzz_shard_4;
    5 => bundle_corpus_shard_5, bundle_fuzz_shard_5;
}

fn decode(value: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(value.as_str().expect("base64 text")).expect("base64")
}

fn number(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("number")).expect("fits")
}

/// A case's archive: its bytes, or the stored zip its recipe describes.
fn archive(case: &Value) -> Vec<u8> {
    let Some(recipe) = case.get("recipe") else { return decode(&case["bundleBase64"]) };
    let entries = recipe["entries"].as_array().expect("entries").iter().map(|entry| {
        let (mut bytes, tail) = (decode(&entry["headBase64"]), decode(&entry["tailBase64"]));
        bytes.resize(number(&entry["size"]) - tail.len(), u8::try_from(number(&entry["fill"])).expect("a byte"));
        bytes.extend(tail);
        let crc = u32::try_from(number(&entry["crc32"])).expect("a CRC");
        (entry["name"].as_str().expect("name").to_owned(), Cow::Owned(bytes), crc)
    });
    stored_zip(&entries.collect::<Vec<_>>())
}

/// A zip of stored entries, each its name, bytes and CRC, laid out as the canonical writers do.
fn stored_zip(entries: &[(String, Cow<'_, [u8]>, u32)]) -> Vec<u8> {
    let (mut local, mut central) = (Vec::new(), Vec::new());
    let u16 = |n: usize| u16::try_from(n).expect("16 bits").to_le_bytes();
    let u32 = |n: usize| u32::try_from(n).expect("32 bits").to_le_bytes();
    for (name, bytes, crc) in entries {
        let mut head = [u16(20), u16(0), u16(0), u16(0), u16(0x21)].concat();
        head.extend([crc.to_le_bytes(), u32(bytes.len()), u32(bytes.len())].concat());
        head.extend([u16(name.len()), u16(0)].concat());
        central.extend([b"PK\x01\x02".as_slice(), &u16(20), &head, &[0; 10], &u32(local.len()), name.as_bytes()].concat());
        local.extend([b"PK\x03\x04".as_slice(), &head, name.as_bytes()].concat());
        local.extend_from_slice(bytes);
    }
    let (count, offset) = (u16(entries.len()), u32(local.len()));
    local.extend_from_slice(&central);
    local.extend([b"PK\x05\x06\0\0\0\0".as_slice(), &count, &count, &u32(central.len()), &offset, &[0; 2]].concat());
    local
}

#[test]
fn bundle_corpus_names_every_code_the_reader_knows() {
    let document = document("corpus.json");
    let listed: Vec<&str> = document["errorCodes"].as_array().expect("codes").iter().filter_map(Value::as_str).collect();
    let known: Vec<&str> = BundleCode::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(listed, known);
}

#[test]
fn an_accepted_bundle_hands_back_its_spec_assets_and_fonts() {
    let all = cases("corpus.json");
    let case = all.iter().find(|c| c["name"] == "golden-image-font").expect("case");
    let bytes = archive(case);
    let bundle = verify(&bytes).expect("accepted");
    assert!(bundle.media.is_empty());
    assert_eq!(bundle.assets.keys().collect::<Vec<_>>(), ["image"]);
    assert_eq!(bundle.fonts.keys().collect::<Vec<_>>(), ["font"]);
    assert_eq!(bundle.assets["image"].media_type, "image/png");
    assert!(bundle.spec.starts_with(b"{"));
}

#[test]
fn bundle_bytes_that_are_not_a_zip_are_refused() {
    for bytes in [&b""[..], b"PK", b"not a zip at all"] {
        assert_eq!(verify(bytes).expect_err("refused").code, BundleCode::NotAZip);
    }
}

#[test]
fn the_corpus_states_the_limits_this_reader_has() {
    let ours = serde_json::json!({
        "entries": bundle::MAX_ENTRIES,
        "plainEntries": bundle::MAX_PLAIN_ENTRIES,
        "mediaEntries": bundle::MAX_MEDIA_ENTRIES,
        "spec": bundle::MAX_SPEC_BYTES,
        "manifest": bundle::MAX_MANIFEST_BYTES,
        "mediaFile": 67_108_864,
        "captions": 262_144,
        "mediaTotal": 134_217_728,
        "expanded": bundle::MAX_EXPANDED_BYTES,
        "compressed": bundle::MAX_COMPRESSED_BYTES,
        "ratio": bundle::MAX_RATIO,
    });
    assert_eq!(document("corpus.json")["caps"], ours);
}

#[test]
fn an_accepted_bundle_hands_back_its_media_without_copying_it() {
    let all = cases("corpus.json");
    let case = all.iter().find(|c| c["name"] == "golden-media-every-kind").expect("case");
    let bytes = archive(case);
    let bundle = verify(&bytes).expect("accepted");
    let kinds: Vec<_> = bundle.media.iter().map(|(id, m)| (id.as_str(), m.media_type.as_str())).collect();
    let expected = [
        ("m4a", "audio/mp4"),
        ("mp3", "audio/mpeg"),
        ("mp4", "video/mp4"),
        ("ogg", "audio/ogg"),
        ("vtt", "text/vtt"),
        ("webm", "video/webm"),
    ];
    assert_eq!(kinds, expected);
    assert_eq!(bundle.assets.keys().collect::<Vec<_>>(), ["cover", "poster"]);
    assert!(bundle.media.values().all(|m| matches!(m.bytes, Cow::Borrowed(_))), "stored entries borrow the archive");
}

#[test]
fn media_over_its_total_is_refused_though_every_file_fits() {
    let half = vec![0u8; 67_108_864];
    let crc = crc32fast::hash(&half);
    let file = |digit: &str, bytes: &[u8], crc| (format!("media/{}.mp4", digit.repeat(64)), Cow::Owned(bytes.to_vec()), crc);
    let bytes = stored_zip(&[file("0", &half, crc), file("1", &half, crc), file("2", b"x", crc32fast::hash(b"x"))]);
    let error = verify(&bytes).expect_err("refused");
    assert_eq!(error.code, BundleCode::ExpandedTooLarge);
    assert_eq!(error.path, Some(format!("media/{}.mp4", "2".repeat(64))));
}
