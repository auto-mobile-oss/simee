//! docs/recording-format.md's tables (#6294), from the snapshot that `sim-recording`'s `tests/schema.rs` makes of the
//! types (`testdata/format-v1.json`): `cargo xtask docs` writes them, and this test fails when they differ. It is here,
//! with the other tests that read a document, because an edit of the document then runs these tests and no more.

use serde_json::Value;
use sim_core::generated::{cell, splice};

const DOC: &str = "/../../docs/recording-format.md";
const FORMAT: &str = "/../../crates/sim-recording/testdata/format-v1.json";

fn path(from_here: &str) -> String {
    let root = std::env::var("SIMEE_REPO_ROOT").ok().filter(|r| !r.is_empty());
    match root {
        Some(root) => format!("{root}{}", from_here.trim_start_matches("/../..")),
        None => format!("{}{from_here}", env!("CARGO_MANIFEST_DIR")),
    }
}

fn read(from_here: &str) -> String {
    let path = path(from_here);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The rows of `fields`, each named by what follows `prefix` in its path. `rewritten`: simee writes the file again, so
/// what it drops then is said.
fn table(fields: &[&Value], prefix: &str, rewritten: bool) -> String {
    let mut out = "| Field | Type | Required | What it is |\n|---|---|---|---|\n".to_owned();
    for f in fields {
        let text = |k: &str| f[k].as_str().unwrap_or_default();
        let name = text("path").strip_prefix(prefix).unwrap_or(text("path"));
        let mut kind = match f["values"].as_array() {
            Some(v) => v.iter().filter_map(Value::as_str).map(|v| format!("`{v}`")).collect::<Vec<_>>().join(", "),
            None => text("type").to_owned(),
        };
        if f["nullable"] == true {
            kind += ", or `null`";
        }
        let required = if f["required"] == true { "yes" } else { "" };
        let reserved = if f["reserved"] == true { "*Reserved.* " } else { "" };
        let drops = if rewritten && f["drops_unknown"] == true {
            ". simee drops a field it doesn't know here when it writes the manifest"
        } else {
            ""
        };
        out += &format!("| `{name}` | {} | {required} | {reserved}{}{drops} |\n", cell(&kind), cell(text("about")));
    }
    out
}

/// `manifest.json`: its own fields, then a table for each object in it.
fn manifest(format: &Value) -> String {
    let fields: Vec<&Value> = format["manifest"].as_array().expect("the manifest's fields").iter().collect();
    let path = |f: &Value| f["path"].as_str().unwrap_or_default().to_owned();
    let (own, inner): (Vec<&Value>, Vec<&Value>) = fields.iter().partition(|f| !path(f).contains('.'));
    let mut out = table(&own, "", true);
    for object in own {
        let name = path(object);
        let list = format!("{name}[].");
        let prefix = if inner.iter().any(|f| path(f).starts_with(&list)) { list } else { format!("{name}.") };
        let rows: Vec<&Value> = inner.iter().filter(|f| path(f).starts_with(&prefix)).copied().collect();
        if !rows.is_empty() {
            let each = if prefix.ends_with("[].") { ", each entry" } else { "" };
            out += &format!("\n### `{name}`{each}\n\n{}", table(&rows, &prefix, true));
        }
    }
    out
}

fn lines(format: &Value) -> String {
    let mut out = Vec::new();
    for (file, fields) in format["lines"].as_object().expect("the tracks' lines") {
        let fields: Vec<&Value> = fields.as_array().expect("a line's fields").iter().collect();
        out.push(format!("### `{file}`\n\n{}", table(&fields, "", false)));
    }
    out.join("\n")
}

fn metrics(format: &Value) -> String {
    let mut out = "| Metric | Unit | What it is |\n|---|---|---|\n".to_owned();
    for m in format["metrics"].as_array().expect("the metrics") {
        let text = |k: &str| cell(m[k].as_str().unwrap_or_default());
        out += &format!("| `{}` | {} | {} |\n", text("name"), text("unit"), text("about"));
    }
    out
}

#[test]
fn recording_format_tables_are_current() {
    let format: Value = serde_json::from_str(&read(FORMAT)).expect("format-v1.json");
    let old = read(DOC);
    let new = splice(&old, "recording-manifest", &manifest(&format))
        .and_then(|d| splice(&d, "recording-lines", &lines(&format)))
        .and_then(|d| splice(&d, "recording-metrics", &metrics(&format)));
    let new = new.expect("the document's blocks");
    if new != old {
        assert!(std::env::var_os("SIMEE_BLESS").is_some_and(|v| v == "1"), "docs/recording-format.md is stale: run `cargo xtask docs`");
        std::fs::write(path(DOC), new).expect("write the document");
    }
}
