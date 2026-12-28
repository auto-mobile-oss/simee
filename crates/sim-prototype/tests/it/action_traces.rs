//! The shared action traces (`ondevice/test/fixtures/prototype-spec/action-traces`) on the
//! device-free runtime: each step runs one tap's actions or advances the fake clock, then the
//! state, `/data`, stack paths, pager pages and shown flag it names are compared. One test per
//! trace; `every_trace_has_a_test` fails when a trace is added without one, so none is skipped
//! silently. All 11 traces pass.

use serde_json::{Value, json};
use simee_prototype::json::json_equal;
use simee_prototype::runtime::Runtime;
use std::path::Path;

fn traces() -> Vec<Value> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-spec/action-traces");
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("action-traces directory").map(|e| e.expect("entry").path()).collect();
    files.sort();
    files
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .flat_map(|p| serde_json::from_str::<Vec<Value>>(&std::fs::read_to_string(p).expect("trace file")).expect("trace JSON"))
        .collect()
}

fn name(trace: &Value) -> &str {
    trace["name"].as_str().expect("trace name")
}

/// The first mismatch, or `None` when every step matched.
fn run_trace(trace: &Value) -> Option<String> {
    let mut runtime = match Runtime::show(trace["spec"].clone()) {
        Ok(runtime) => runtime,
        Err(error) => return Some(format!("spec refused: {error}")),
    };
    for (index, step) in trace["steps"].as_array().expect("steps").iter().enumerate() {
        let result = match step.get("actions").and_then(Value::as_array) {
            Some(actions) => runtime.run(actions),
            None => runtime.advance(step["advanceMs"].as_u64().expect("advanceMs")),
        };
        if let Err(error) = result {
            return Some(format!("step {index}: {error}"));
        }
        let snapshot = runtime.inspect();
        let actual = json!({
            "state": snapshot.state,
            "data": snapshot.data,
            "stacks": snapshot.stacks,
            "pages": snapshot.pages,
            "shown": snapshot.shown,
        });
        for (key, want) in step["expect"].as_object().expect("expect") {
            if !json_equal(&actual[key], want) {
                return Some(format!("step {index}: {key} expected {want}, got {}", actual[key]));
            }
        }
    }
    None
}

fn check(wanted: &str) {
    let all = traces();
    let trace = all.iter().find(|t| name(t) == wanted).unwrap_or_else(|| panic!("no trace named {wanted:?}"));
    if let Some(failure) = run_trace(trace) {
        panic!("{wanted}: {failure}");
    }
}

macro_rules! trace_tests {
    ($($test:ident => $trace:literal,)*) => {
        const LISTED: &[&str] = &[$($trace),*];
        $(#[test] fn $test() { check($trace); })*
    };
}

trace_tests! {
    data_actions_write_data => "data actions write /data",
    prepend_inserts_one_row => "prependData inserts one row at the start",
    upsert_replaces_same_key => "upsertData replaces the row with the same key",
    dismiss_cancels_timers => "dismiss cancels pending timers",
    dismiss_skips_later_actions => "dismiss ends the prototype and skips later actions",
    stack_actions_move_the_path => "stack actions move the path",
    set_stack_replaces_the_path => "setStack replaces the whole path",
    set_page_clamps => "setPage moves and clamps the pager",
    state_actions_in_order => "state actions write their keys in order",
    timers_fire_on_the_fake_clock => "timers fire on the fake clock",
    repeating_timer_stops_after_max_runs => "a repeating timer stops after maxRuns",
}

#[test]
fn every_trace_has_a_test() {
    let all = traces();
    let names: Vec<&str> = all.iter().map(name).collect();
    for n in &names {
        assert!(LISTED.contains(n), "trace {n:?} has no test above: add one, or list why the runtime can't run it");
    }
    assert_eq!(names.len(), LISTED.len(), "a test names a trace that is gone");
}
