//! The library module rule (R1): an imported spec reaches no `sensitive` platform call or event
//! handler. The `library-modules` fixtures are the on-device validators' own (Kotlin's
//! `PrototypeLibraryModulesTest`, Swift's `PrototypeLibraryModuleRule`): the same spec is accepted
//! as authored, and as a library it is refused at the fixture's path and message, or accepted
//! for a `valid-` fixture.

use serde_json::Value;
use simee_prototype::{ValidationOptions, validate_value};
use std::path::Path;

fn fixtures() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-spec/library-modules");
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("fixture directory").filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    files
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("fixture");
            (p.file_name().expect("name").to_string_lossy().into_owned(), serde_json::from_str(&text).expect("json"))
        })
        .collect()
}

#[test]
fn the_fixtures_cover_refused_calls_a_refused_handler_and_accepted_modules() {
    let all = fixtures();
    assert_eq!(all.iter().filter(|(n, _)| n.starts_with("valid-")).count(), 3);
    assert_eq!(all.iter().filter(|(n, _)| !n.starts_with("valid-")).count(), 4);
}

#[test]
fn library_module_fixtures_give_the_device_answers() {
    for (name, fixture) in fixtures() {
        let spec = &fixture["spec"];
        assert_eq!(fixture["options"], serde_json::json!({"library": true}), "{name}");
        validate_value(spec, &ValidationOptions::default())
            .unwrap_or_else(|e| panic!("{name}: authored spec refused: {} {}", e.path, e.message));
        let library = validate_value(spec, &ValidationOptions { library: true, ..ValidationOptions::default() });
        match fixture["expectedPath"].as_str() {
            None => assert!(name.starts_with("valid-") && library.is_ok(), "{name}: {library:?}"),
            Some(path) => {
                let error = library.expect_err(&name);
                assert_eq!(
                    (error.path.as_str(), error.message.as_str()),
                    (path, fixture["expectedMessage"].as_str().expect("message")),
                    "{name}"
                );
            }
        }
    }
}
