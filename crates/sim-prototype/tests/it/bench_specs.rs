//! The specs `scripts/bench/prototype-frame.py` times: a stamped app takes them, whole.

use simee_prototype::{ValidationOptions, validate_spec};

const SPECS: [(&str, &str); 3] = [
    ("small", include_str!("../../testdata/bench/small.json")),
    ("chat", include_str!("../../testdata/bench/chat.json")),
    ("network", include_str!("../../testdata/bench/network.json")),
];

#[test]
fn the_benchmarks_specs_are_valid_for_a_stamped_app() {
    let options = ValidationOptions { large_budget: true, ..ValidationOptions::default() };
    let refused: Vec<String> = SPECS
        .iter()
        .filter_map(|(name, spec)| validate_spec(spec, &options).err().map(|e| format!("{name} at {}: {}", e.path, e.message)))
        .collect();
    assert!(refused.is_empty(), "{refused:#?}");
}

/// Two of them stand for a whole product and one for a small one: a spec that shrank would time something else.
#[test]
fn the_large_ones_are_large() {
    let sizes = SPECS.map(|(_, spec)| spec.len());
    assert!(sizes[0] < 8 << 10 && sizes[1] > 64 << 10 && sizes[2] > 64 << 10, "{sizes:?}");
}
