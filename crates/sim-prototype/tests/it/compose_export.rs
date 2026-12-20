//! The Compose export over the shared spec corpus: every valid spec renders, the output is
//! stable (golden files in `testdata/compose-golden`; `SIMEE_UPDATE_GOLDEN=1` rewrites them),
//! and no spec text reaches the source outside a string literal or a numbered warning.

use serde_json::Value;
use simee_prototype::compose_export::{ComposeOptions, export_compose};
use std::path::{Path, PathBuf};

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn valid_specs() -> Vec<(String, Value)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(testdata().join("prototype-spec/valid"))
        .expect("corpus")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            let spec = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            Some((p.file_stem()?.to_string_lossy().into_owned(), spec))
        })
        .collect()
}

#[test]
fn every_valid_spec_exports_with_balanced_braces() {
    let specs = valid_specs();
    assert!(specs.len() > 400, "the corpus is read");
    for (name, spec) in specs {
        let out = export_compose(&spec, &ComposeOptions::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        // Braces outside string literals balance: the file is one well-formed function.
        let (mut depth, mut in_str, mut esc) = (0i64, false, false);
        for line in out.source.lines().filter(|l| !l.trim_start().starts_with("//")) {
            let code = line.split(" // ").next().unwrap_or(line);
            for c in code.chars() {
                match (in_str, esc, c) {
                    (true, true, _) => esc = false,
                    (true, false, '\\') => esc = true,
                    (true, false, '"') => in_str = false,
                    (false, _, '"') => in_str = true,
                    (false, _, '{') => depth += 1,
                    (false, _, '}') => depth -= 1,
                    _ => {}
                }
            }
            assert!(!in_str, "{name}: a string literal spans lines: {line}");
        }
        assert_eq!(depth, 0, "{name}: unbalanced braces\n{}", out.source);
    }
}

/// Specs whose export is pinned byte for byte.
const GOLDEN: &[&str] = &["doc-example-1", "checks-form", "component-gallery", "data-text-placeholders", "chat-scroll"];

#[test]
fn golden_exports() {
    let specs = valid_specs();
    for name in GOLDEN {
        let (_, spec) = specs.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is in the corpus"));
        let out = export_compose(spec, &ComposeOptions::default()).expect("exports");
        let mut text = out.source;
        for w in &out.warnings {
            text.push_str(&format!("// warning: {w}\n"));
        }
        let path = testdata().join("compose-golden").join(format!("{name}.kt"));
        if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
            std::fs::write(&path, &text).expect("write golden");
        }
        let want =
            std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("{} is missing: run with SIMEE_UPDATE_GOLDEN=1", path.display()));
        assert_eq!(text, want, "{name}: the export changed; review it, then SIMEE_UPDATE_GOLDEN=1");
    }
}
