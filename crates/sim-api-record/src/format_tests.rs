//! Whether what this crate writes is what the format's snapshot says (#6294,
//! `crates/sim-recording/testdata/format-v1.json`, which docs/recording-format.md's tables come from). The types in
//! `sim-recording` are held to it there; the lines and fields that have no type there are held here, where they are
//! written: [`check`] is called on recordings that the other tests make with real takes, saves and flows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};
use sim_core::logline::{LogLine, Source, Stamp};

use super::segments::IndexLine;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sim-recording/testdata");
pub(super) const MANIFEST: &str = "manifest.json";
pub(super) const SEGMENTS: &str = "video/index.jsonl";
const LOGS: &str = "logs/<source>.jsonl";
const CLIENT: &str = "client/<name>.jsonl";

fn format() -> Value {
    serde_json::from_slice(&std::fs::read(format!("{DIR}/format-v1.json")).unwrap()).unwrap()
}

/// Every field that a client track's line may have.
pub(super) fn client_fields() -> BTreeSet<String> {
    fields(&format(), CLIENT).iter().map(|f| f["path"].as_str().unwrap().to_owned()).collect()
}

/// The fields of `file`: the manifest, or a file of lines.
fn fields(format: &Value, file: &str) -> Vec<Value> {
    let all = if file == MANIFEST { &format["manifest"] } else { &format["lines"][file] };
    all.as_array().unwrap_or_else(|| panic!("the format has no {file}")).clone()
}

fn fits(field: &Value, v: &Value) -> bool {
    let list = |of: fn(&Value) -> bool| v.as_array().is_some_and(|a| a.iter().all(of));
    if v.is_null() && field["type"] != "any" {
        return field["nullable"] == true;
    }
    match field["type"].as_str().unwrap() {
        "any" => true,
        "string" => v.is_string(),
        "bool" => v.is_boolean(),
        "enum" => field["values"].as_array().unwrap().contains(v),
        "u16" => v.as_u64().is_some_and(|n| u16::try_from(n).is_ok()),
        "u32" => v.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
        "u64" => v.is_u64(),
        "i64" => v.is_i64(),
        "f64" => v.is_number(),
        "object" => v.is_object(),
        "map of strings" => v.as_object().is_some_and(|m| m.values().all(Value::is_string)),
        "list of strings" => list(Value::is_string),
        "list of u64" => list(Value::is_u64),
        "list of objects" => list(Value::is_object),
        other => panic!("a type this test doesn't know: {other}"),
    }
}

/// Holds the object `v`, whose fields begin with `prefix`, to `fields`, and adds the paths it has to `seen`.
fn hold(fields: &[Value], prefix: &str, v: &Value, seen: &mut BTreeSet<String>) -> Result<(), String> {
    let object = v.as_object().ok_or(format!("{prefix}: not an object"))?;
    for (key, value) in object {
        let path = format!("{prefix}{key}");
        let field = fields.iter().find(|f| f["path"] == *path).ok_or(format!("`{path}` isn't in the format"))?;
        if !fits(field, value) {
            return Err(format!("`{path}` is {value}, and the format says {}", field["type"]));
        }
        match (field["type"].as_str(), value) {
            (Some("object"), Value::Object(_)) => hold(fields, &format!("{path}."), value, seen)?,
            (Some("list of objects"), Value::Array(items)) => {
                for item in items {
                    hold(fields, &format!("{path}[]."), item, seen)?;
                }
            }
            _ => {}
        }
        seen.insert(path);
    }
    let here = |f: &&Value| f["path"].as_str().unwrap().strip_prefix(prefix).is_some_and(|rest| !rest.contains('.'));
    match fields.iter().filter(here).find(|f| f["required"] == true && !seen_in(object, f, prefix)) {
        Some(f) => Err(format!("{} is required and isn't there", f["path"])),
        None => Ok(()),
    }
}

fn seen_in(object: &serde_json::Map<String, Value>, field: &Value, prefix: &str) -> bool {
    object.contains_key(&field["path"].as_str().unwrap()[prefix.len()..])
}

/// Holds one value of `file` to the format; the fields it has.
fn check_value(file: &str, v: &Value) -> Result<BTreeSet<String>, String> {
    let mut seen = BTreeSet::new();
    hold(&fields(&format(), file), "", v, &mut seen).map_err(|e| format!("{file}: {e}"))?;
    Ok(seen)
}

/// Holds one file of the recording in `dir` to the format; the fields that its lines have.
#[track_caller]
pub(super) fn check_file(dir: &Path, file: &str) -> BTreeSet<String> {
    let kind = match file.split_once('/') {
        Some(("logs", _)) => LOGS,
        Some(("client", _)) => CLIENT,
        _ => file,
    };
    let text = std::fs::read_to_string(dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
    if file == MANIFEST {
        let mut m: Value = serde_json::from_str(&text).unwrap();
        // What marks a fixture; simee doesn't write it.
        m.as_object_mut().unwrap().remove("synthetic");
        return check_value(kind, &m).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    }
    let (fields, mut seen) = (fields(&format(), kind), BTreeSet::new());
    // A line that was cut short is skipped, as a reader does.
    for line in text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        hold(&fields, "", &line, &mut seen).unwrap_or_else(|e| panic!("{}: {file}: {e}: {line}", dir.display()));
    }
    seen
}

/// Holds the whole recording in `dir` to the format: its manifest, and each file of lines there is.
#[track_caller]
pub(super) fn check(dir: &Path) {
    check_file(dir, MANIFEST);
    for file in format()["lines"].as_object().unwrap().keys().filter(|f| ![LOGS, CLIENT].contains(&f.as_str()) && dir.join(f).is_file()) {
        check_file(dir, file);
    }
    for of in ["logs", "client"] {
        for track in std::fs::read_dir(dir.join(of)).into_iter().flatten() {
            let name = track.unwrap().file_name().into_string().unwrap();
            // A hidden one is an import's work file.
            if name.ends_with(".jsonl") && !name.starts_with('.') {
                check_file(dir, &format!("{of}/{name}"));
            }
        }
    }
}

#[test]
fn the_committed_recordings_have_only_what_the_format_names() {
    let mut checked = 0;
    for e in std::fs::read_dir(format!("{DIR}/recordings/v1")).unwrap() {
        let dir = e.unwrap().path();
        // Its unknown fields are what it is for.
        if !dir.ends_with("unknown-fields") {
            check(&dir);
            checked += 1;
        }
    }
    assert!(checked >= 12, "{checked}");
}

/// The literal names every field, so a new one fails to build here until the format has it.
#[test]
fn a_line_of_the_segment_index_is_the_formats() {
    let line = |init| IndexLine { seq: 1, t_ns: 2, end_ns: 3, bytes: 4, idr_t_ns: vec![2], samples: 5, init };
    let seen = check_value(SEGMENTS, &serde_json::to_value(line(Some("init-000001.mp4".into()))).unwrap()).unwrap();
    let named: BTreeSet<String> = fields(&format(), SEGMENTS).iter().map(|f| f["path"].as_str().unwrap().to_owned()).collect();
    assert_eq!(seen, named, "and the format names nothing else");
    check_value(SEGMENTS, &serde_json::to_value(line(None)).unwrap()).unwrap();
}

#[test]
fn a_log_row_is_the_formats_and_its_stamp_is_as_the_source_gave_it() {
    for (source, stamp) in [
        (Source::Logcat, Stamp::GuestMonotonic(24_000)),
        (Source::Logcat, Stamp::Wall(24_000)),
        (Source::Unified, Stamp::HostTicks(24_000)),
    ] {
        let line = LogLine { source, lvl: 'I', tag: "t".into(), pid: 1, tid: Some(2), msg: "m".into(), stamp };
        let row = serde_json::to_value(line.row(9)).unwrap();
        assert_eq!(row["src_t"], 24_000, "mach ticks stay ticks");
        assert_eq!(check_value(LOGS, &row).unwrap().len(), fields(&format(), LOGS).len());
    }
}

#[test]
fn what_the_format_does_not_name_is_refused() {
    let row = json!({"t": 1, "m": "frames.fps", "v": 60.0});
    let with = |key: &str, v: Value| {
        let mut row = row.clone();
        row[key] = v;
        check_value("perf/samples.jsonl", &row)
    };
    assert!(with("t", 2.into()).is_ok());
    assert!(with("new", 1.into()).unwrap_err().contains("`new` isn't in the format"));
    assert!(with("v", "60".into()).unwrap_err().contains("`v` is \"60\""));
    assert!(check_value("perf/samples.jsonl", &json!({"t": 1, "v": 1.0})).unwrap_err().contains("\"m\" is required"));
}
