//! The shared prototype spec corpus (testdata/prototype-spec, from AutoMobile): every valid
//! spec is accepted and every invalid one rejected at the path (and with the message) its
//! fixture names. `testdata/corpus-baseline.txt` lists the invalid fixtures this crate does not
//! match yet; it only shrinks: a fixture that starts to match must be removed from it.

use base64::Engine as _;
use serde_json::Value;
use simee_prototype::{ValidationOptions, validate_spec, validate_spec_bytes};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

/// The fixture files of `dir`, sorted by name.
fn fixture_files(dir: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root().join("prototype-spec").join(dir))
        .expect("fixture directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
}

fn file_name(path: &Path) -> String {
    path.file_name().expect("name").to_string_lossy().into_owned()
}

fn read_fixtures(files: Vec<PathBuf>) -> Vec<(String, Value)> {
    files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("readable fixture");
            // Valid specs stay text (one has a byte-order mark); the rest are fixture envelopes.
            let value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or(Value::String(text));
            (file_name(&p), value)
        })
        .collect()
}

fn fixtures(dir: &str) -> Vec<(String, Value)> {
    read_fixtures(fixture_files(dir))
}

/// How many tests share each corpus walk: no one test reads every fixture, so nextest runs the
/// shards side by side.
const SHARDS: usize = 8;

/// The shard a fixture belongs to: FNV-1a of its file name, so adding a file moves no other.
fn shard_of(name: &str) -> usize {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    (hash % SHARDS as u64) as usize
}

/// The fixtures of `dir` that `shard` checks; the others are not read.
fn shard_fixtures(dir: &str, shard: usize) -> Vec<(String, Value)> {
    read_fixtures(fixture_files(dir).into_iter().filter(|p| shard_of(&file_name(p)) == shard).collect())
}

/// Every fixture is in exactly one shard of each walk, and no shard is empty.
#[test]
fn every_fixture_falls_in_exactly_one_shard() {
    for dir in ["valid", "invalid"] {
        let all: Vec<String> = fixture_files(dir).iter().map(|p| file_name(p)).collect();
        let mut dealt = vec![0; SHARDS];
        for name in &all {
            dealt[shard_of(name)] += 1;
        }
        assert!(dealt.iter().all(|n| *n > 0), "{dir}: a shard has no fixtures: {dealt:?}");
        assert_eq!(dealt.iter().sum::<usize>(), all.len(), "{dir}: the shards drop or repeat fixtures");
    }
}

fn options(fixture: &Value) -> ValidationOptions {
    let set = |key: &str| {
        fixture["options"][key].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<BTreeSet<_>>())
    };
    ValidationOptions {
        supported_capabilities: set("supportedCapabilities"),
        library: fixture["options"]["library"].as_bool().unwrap_or(false),
        share_asset_ids: set("shareAssetIds"),
        large_budget: false,
    }
}

fn baseline() -> BTreeSet<String> {
    std::fs::read_to_string(root().join("corpus-baseline.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn valid_specs_are_accepted(shard: usize) {
    let mut rejected = Vec::new();
    let valid = baseline_valid();
    for (name, _) in shard_fixtures("valid", shard) {
        let text = std::fs::read_to_string(root().join("prototype-spec/valid").join(&name)).expect("fixture");
        let result = validate_spec(&text, &ValidationOptions::default());
        if let Err(e) = &result {
            if !valid.contains(&name) {
                rejected.push(format!("{name}: {} {}", e.path, e.message));
            }
        } else if valid.contains(&name) {
            rejected.push(format!("{name}: accepted now; remove it from the valid baseline"));
        }
    }
    assert!(rejected.is_empty(), "{} valid fixtures:\n{}", rejected.len(), rejected.join("\n"));
}

fn baseline_valid() -> BTreeSet<String> {
    baseline().into_iter().filter_map(|l| l.strip_prefix("valid/").map(str::to_owned)).collect()
}

/// The fixtures whose message every host compares (the paths are the contract for the rest: the
/// Kotlin and Swift validators word other messages their own way).
fn message_is_contract(name: &str) -> bool {
    [
        "list-",
        "request-append-to-",
        "node-list",
        "listRepeat",
        "action-request-append",
        "lazy_list",
        "share-",
        "glass-",
        "strict-library-secure-",
        "routes-",
        "webview-",
    ]
    .iter()
    .any(|part| name.contains(part))
}

/// A host may add detail after the fixture's message (`Invalid enum value: ...`).
fn message_matches(expected: &str, actual: &str) -> bool {
    actual == expected || actual.strip_prefix(expected).is_some_and(|rest| rest.starts_with(':'))
}

/// The text of an invalid fixture's `spec` member, byte for byte.
fn authored_spec(name: &str) -> String {
    let text = std::fs::read_to_string(root().join("prototype-spec/invalid").join(name)).expect("readable fixture");
    let envelope: std::collections::HashMap<String, Box<serde_json::value::RawValue>> = serde_json::from_str(&text).expect("envelope");
    envelope["spec"].get().to_owned()
}

fn invalid_mismatch(name: &str, fixture: &Value) -> Option<String> {
    let options = options(fixture);
    let result = if let Some(b64) = fixture["rawBytesBase64"].as_str() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).expect("base64");
        validate_spec_bytes(&bytes, &options)
    } else if let Some(raw) = fixture["rawJson"].as_str() {
        validate_spec(raw, &options)
    } else {
        // The spec as authored: a decoded value would iterate its members sorted.
        validate_spec(&authored_spec(name), &options)
    };
    let expected_path = fixture["expectedPath"].as_str().unwrap_or_default();
    match result {
        Ok(()) => Some(format!("accepted; expected {expected_path}")),
        Err(e) if e.path != expected_path => Some(format!("path {} ({}) expected {expected_path}", e.path, e.message)),
        Err(e) => match fixture["expectedMessage"].as_str() {
            Some(m) if message_is_contract(name) && !message_matches(m, &e.message) => {
                Some(format!("message {:?} expected {m:?}", e.message))
            }
            _ => None,
        },
    }
}

fn invalid_specs_are_rejected_as_the_corpus_says(shard: usize) {
    // Rewriting the baseline needs every fixture: shard 0 walks them all and the rest stand down.
    let report = std::env::var_os("PROTOTYPE_CORPUS_REPORT").is_some();
    if report && shard != 0 {
        return;
    }
    let known = baseline();
    let (mut unexpected, mut stale, mut mismatches) = (Vec::new(), Vec::new(), 0);
    let all = if report { fixtures("invalid") } else { shard_fixtures("invalid", shard) };
    for (name, fixture) in &all {
        let key = format!("invalid/{name}");
        match (invalid_mismatch(name, fixture), known.contains(&key)) {
            (Some(why), false) => unexpected.push(format!("{key}: {why}")),
            (None, true) => stale.push(key),
            (Some(_), true) => mismatches += 1,
            (None, false) => {}
        }
    }
    eprintln!("invalid corpus: {} of {} match; {mismatches} in the baseline", all.len() - mismatches - unexpected.len(), all.len());
    if report {
        let header: String = std::fs::read_to_string(root().join("corpus-baseline.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(
            root().join("corpus-baseline.txt"),
            header
                + &unexpected
                    .iter()
                    .map(|l| l.split(':').next().unwrap_or_default().to_owned())
                    .chain(known.iter().filter(|k| k.starts_with("valid/") || !stale.contains(k)).cloned())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join("\n")
                + "\n",
        )
        .expect("write baseline");
    }
    assert!(unexpected.is_empty(), "{} new mismatches:\n{}", unexpected.len(), unexpected.join("\n"));
    assert!(stale.is_empty(), "now matching; remove from corpus-baseline.txt:\n{}", stale.join("\n"));
}

fn inventory() -> Value {
    serde_json::from_str(&std::fs::read_to_string(root().join("prototype-spec/corpus.json")).expect("inventory")).expect("JSON")
}

/// The corpus records one entry (possibly empty) for every valid spec and nothing else.
#[test]
fn the_corpus_records_capabilities_for_every_valid_spec() {
    let inventory = inventory();
    let recorded_names: BTreeSet<&str> =
        inventory["validCapabilities"].as_object().expect("validCapabilities").keys().map(String::as_str).collect();
    let fixture_names: Vec<String> = fixture_files("valid").iter().map(|p| file_name(p)).collect();
    let fixture_names: BTreeSet<&str> = fixture_names.iter().map(String::as_str).collect();
    assert_eq!(recorded_names, fixture_names, "validCapabilities and valid/ name different specs");
}

/// The gate table names exactly the capabilities the corpus records for each valid spec of the
/// shard.
fn capability_gates_agree_with_the_corpus(shard: usize) {
    let inventory = inventory();
    let valid = shard_fixtures("valid", shard);
    let mut mismatched = Vec::new();
    let mut named = 0;
    for (name, spec) in &valid {
        let spec = if spec.is_object() {
            spec.clone()
        } else {
            serde_json::from_str(spec.as_str().unwrap_or_default().trim_start_matches('\u{feff}')).expect("JSON")
        };
        let recorded: BTreeSet<String> = inventory["validCapabilities"][name]
            .as_array()
            .unwrap_or_else(|| panic!("validCapabilities[{name}] is not a list"))
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let computed: BTreeSet<String> = simee_prototype::capability::gate_capabilities(&spec, None).into_iter().collect();
        named += usize::from(!computed.is_empty());
        if computed != recorded {
            mismatched.push(format!("{name}: gates name {computed:?}, the corpus records {recorded:?}"));
        }
    }
    assert!(mismatched.is_empty(), "{} valid specs:\n{}", mismatched.len(), mismatched.join("\n"));
    // The comparison is not vacuous: most valid specs need at least one capability.
    assert!(named > valid.len() / 2, "only {named} of {} valid specs name a capability", valid.len());
}

/// The test per shard, named for it as `sim-api`'s backend shards are (`SHARDS` is 8).
macro_rules! sharded {
    ($walk:ident: $($test:ident = $n:literal),+) => {
        $(
            #[test]
            fn $test() {
                $walk($n - 1);
            }
        )+
    };
}

sharded!(valid_specs_are_accepted:
    valid_specs_are_accepted_1_of_8 = 1,
    valid_specs_are_accepted_2_of_8 = 2,
    valid_specs_are_accepted_3_of_8 = 3,
    valid_specs_are_accepted_4_of_8 = 4,
    valid_specs_are_accepted_5_of_8 = 5,
    valid_specs_are_accepted_6_of_8 = 6,
    valid_specs_are_accepted_7_of_8 = 7,
    valid_specs_are_accepted_8_of_8 = 8);
sharded!(invalid_specs_are_rejected_as_the_corpus_says:
    invalid_specs_are_rejected_as_the_corpus_says_1_of_8 = 1,
    invalid_specs_are_rejected_as_the_corpus_says_2_of_8 = 2,
    invalid_specs_are_rejected_as_the_corpus_says_3_of_8 = 3,
    invalid_specs_are_rejected_as_the_corpus_says_4_of_8 = 4,
    invalid_specs_are_rejected_as_the_corpus_says_5_of_8 = 5,
    invalid_specs_are_rejected_as_the_corpus_says_6_of_8 = 6,
    invalid_specs_are_rejected_as_the_corpus_says_7_of_8 = 7,
    invalid_specs_are_rejected_as_the_corpus_says_8_of_8 = 8);
sharded!(capability_gates_agree_with_the_corpus:
    capability_gates_agree_with_the_corpus_1_of_8 = 1,
    capability_gates_agree_with_the_corpus_2_of_8 = 2,
    capability_gates_agree_with_the_corpus_3_of_8 = 3,
    capability_gates_agree_with_the_corpus_4_of_8 = 4,
    capability_gates_agree_with_the_corpus_5_of_8 = 5,
    capability_gates_agree_with_the_corpus_6_of_8 = 6,
    capability_gates_agree_with_the_corpus_7_of_8 = 7,
    capability_gates_agree_with_the_corpus_8_of_8 = 8);
