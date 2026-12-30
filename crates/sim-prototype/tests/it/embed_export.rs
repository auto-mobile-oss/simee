//! The embed export over the shared spec corpus: every valid spec exports to an envelope that
//! parses back to the same spec, the output is stable (golden files in `testdata/embed-golden`,
//! `.embed.txt` so no tool takes them for source; `SIMEE_UPDATE_GOLDEN=1` rewrites them) and
//! hostile strings never leave their JSON string.

use serde_json::Value;
use simee_prototype::embed_export::{GlyphShape, GlyphSource, SnippetOptions, embed_snippet, export_embed};
use std::path::{Path, PathBuf};

/// Names starting with a letter before `n` have a glyph; the rest are missing.
struct Half;
impl GlyphSource for Half {
    fn glyph(&self, name: &str, variant: &str) -> Option<Vec<GlyphShape>> {
        name.chars().next().filter(|c| *c < 'n')?;
        Some(vec![GlyphShape { tag: "path".into(), attrs: vec![("d".into(), format!("M0 0h24 {name} {variant}"))] }])
    }
}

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
fn every_valid_spec_round_trips_through_its_envelope() {
    let specs = valid_specs();
    assert!(specs.len() > 400, "the corpus is read");
    for (name, spec) in specs {
        let out = export_embed(&spec, &Half);
        let env: Value = serde_json::from_str(&out.text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(env["format"], "automobile-prototype-embed", "{name}");
        assert_eq!(env["version"], 1, "{name}");
        assert_eq!(env["spec"], spec, "{name}: the spec is carried whole");
        let requires: Vec<String> =
            env["requires"].as_array().expect("requires").iter().map(|v| v.as_str().expect("ok").to_owned()).collect();
        assert_eq!(requires, out.requires, "{name}");
        assert!(requires.windows(2).all(|w| w[0] < w[1]), "{name}: requires is sorted and unique");
        let glyphs = env.get("glyphs").and_then(Value::as_object);
        assert_eq!(glyphs.map_or(0, |g| g.len()), out.glyph_keys.len(), "{name}");
        assert_eq!(env.get("iconMissing").and_then(Value::as_array).map_or(0, Vec::len), out.icon_missing.len(), "{name}");
        assert_eq!(out, export_embed(&spec, &Half), "{name}: deterministic");
        let page = embed_snippet(&out, &SnippetOptions { module_src: "./prototype-web.js".into(), ..Default::default() }).expect("snippet");
        assert_eq!(page.matches("</script>").count(), 2, "{name}: no spec text closes a script");
        assert!(!page.contains("<!--") && !page.contains('\u{2028}') && !page.contains('\u{2029}'), "{name}");
    }
}

/// Specs whose export is pinned byte for byte: icons, implicit glyphs, requires, many nodes.
const GOLDEN: &[&str] = &["doc-example-1", "checks-form", "component-gallery", "data-text-placeholders", "icon-effects", "chat-scroll"];

#[test]
fn golden_exports() {
    let specs = valid_specs();
    for name in GOLDEN {
        let (_, spec) = specs.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is in the corpus"));
        let out = export_embed(spec, &Half);
        let mut text = out.text.clone();
        text.push('\n');
        for w in &out.warnings {
            text.push_str(&format!("warning: {w}\n"));
        }
        let path = testdata().join("embed-golden").join(format!("{name}.embed.txt"));
        if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(&path, &text).expect("write golden");
        }
        let want =
            std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("{} is missing: run with SIMEE_UPDATE_GOLDEN=1", path.display()));
        assert_eq!(text, want, "{name}: the export changed; review it, then SIMEE_UPDATE_GOLDEN=1");
    }
}

#[test]
fn the_corpus_uses_icons_and_capabilities() {
    let specs = valid_specs();
    let with_glyphs = specs.iter().filter(|(_, s)| !export_embed(s, &Half).glyph_keys.is_empty()).count();
    let with_missing = specs.iter().filter(|(_, s)| !export_embed(s, &Half).icon_missing.is_empty()).count();
    let with_requires = specs.iter().filter(|(_, s)| !export_embed(s, &Half).requires.is_empty()).count();
    assert!(with_glyphs > 5 && with_missing > 5 && with_requires > 20, "{with_glyphs} {with_missing} {with_requires}");
}
