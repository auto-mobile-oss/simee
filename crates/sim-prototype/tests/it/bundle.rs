//! AutoMobile's bundle import corpus (`ondevice/test/fixtures/prototype-bundle`): every accept case
//! is accepted, every reject refused with its exact code (and path, where the case names one), and
//! every fuzz case agrees with the TypeScript verdict recorded beside it. Each shard reads the cases
//! whose index falls in it, so nextest runs them side by side and none comes near a second.

use base64::Engine as _;
use serde_json::Value;
use simee_prototype::bundle::{BundleCode, verify};
use std::path::Path;

const SHARDS: usize = 6;

fn cases(file: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-bundle").join(file);
    let text = std::fs::read_to_string(&path).expect("corpus file");
    let mut document: Value = serde_json::from_str(&text).expect("corpus JSON");
    match document["cases"].take() {
        Value::Array(cases) => cases,
        other => panic!("cases is not an array: {other}"),
    }
}

/// Runs the cases of `file` that belong to `shard`; returns how many there were.
fn check(file: &str, shard: usize) -> usize {
    let mut seen = 0;
    for case in cases(file).iter().enumerate().filter(|(index, _)| index % SHARDS == shard).map(|(_, case)| case) {
        let name = case["name"].as_str().expect("name");
        let result = verify(&decode(case));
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

fn decode(case: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(case["bundleBase64"].as_str().expect("bundle")).expect("base64")
}

#[test]
fn bundle_corpus_names_every_code_the_reader_knows() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-bundle/corpus.json");
    let document: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("corpus file")).expect("corpus JSON");
    let listed: Vec<&str> = document["errorCodes"].as_array().expect("codes").iter().filter_map(Value::as_str).collect();
    let known: Vec<&str> = BundleCode::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(listed, known);
}

#[test]
fn an_accepted_bundle_hands_back_its_spec_assets_and_fonts() {
    let all = cases("corpus.json");
    let case = all.iter().find(|c| c["name"] == "golden-image-font").expect("case");
    let bundle = verify(&decode(case)).expect("accepted");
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
