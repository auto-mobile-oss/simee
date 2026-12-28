//! The shared patch fixtures (testdata/prototype-spec/patch): each applies `ops` to `spec` and
//! either fails at `expectedPath` while applying, fails validation of the patched spec, or
//! yields `expected`.

use serde_json::Value;
use simee_prototype::json::json_equal;
use simee_prototype::patch::{PatchOptions, apply_patch};
use simee_prototype::{ValidationOptions, validate_value};
use std::path::Path;

fn fixtures() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-spec/patch");
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("patch directory").filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    files
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("fixture");
            (p.file_name().expect("name").to_string_lossy().into_owned(), serde_json::from_str(&text).expect("JSON"))
        })
        .collect()
}

#[test]
fn every_patch_fixture_behaves_as_the_corpus_says() {
    let all = fixtures();
    assert!(all.len() >= 100, "fixture directory is populated");
    let mut failures = Vec::new();
    for (name, f) in &all {
        let (spec, ops) = (&f["spec"], &f["ops"]);
        let (pristine_spec, pristine_ops) = (spec.clone(), ops.clone());
        if let Err(e) = validate_value(spec, &ValidationOptions::default()) {
            failures.push(format!("{name}: the base spec is invalid: {} {}", e.path, e.message));
            continue;
        }
        let options = PatchOptions { skip_state_tests: f["stateTests"] == "skip" };
        let result = apply_patch(spec, ops, options);
        let expected_error = (f["expectedPath"].as_str(), f["expectedMessage"].as_str());
        let problem = match (f["stage"].as_str(), result) {
            (Some("apply"), Err(e)) => (Some(e.path.as_str()) != expected_error.0 || Some(e.message.as_str()) != expected_error.1)
                .then(|| format!("error {} {}", e.path, e.message)),
            (Some("apply"), Ok(_)) => Some("applied".to_owned()),
            (_, Err(e)) => Some(format!("unexpected apply error {} {}", e.path, e.message)),
            (Some("validate"), Ok(patched)) => match validate_value(&patched, &ValidationOptions::default()) {
                Ok(()) => Some("patched spec validated".to_owned()),
                Err(e) => (Some(e.path.as_str()) != expected_error.0 || Some(e.message.as_str()) != expected_error.1)
                    .then(|| format!("validation error {} {}", e.path, e.message)),
            },
            (_, Ok(patched)) => (!json_equal(&patched, &f["expected"])
                || validate_value(&f["expected"], &ValidationOptions::default()).is_err())
            .then(|| "result differs from expected".to_owned()),
        };
        if let Some(problem) = problem {
            failures.push(format!("{name}: {problem}; expected {expected_error:?}"));
        }
        assert_eq!(spec, &pristine_spec, "{name}: spec changed");
        assert_eq!(ops, &pristine_ops, "{name}: ops changed");
    }
    assert!(failures.is_empty(), "{} patch fixtures:\n{}", failures.len(), failures.join("\n"));
}
