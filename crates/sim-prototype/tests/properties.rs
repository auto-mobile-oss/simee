//! Property tests: the validator and the patch protocol never panic and keep their promises
//! for arbitrary input.

use proptest::prelude::*;
use serde_json::{Map, Value, json};
use simee_prototype::conflict::{DataPatchGuard, DataWriteLog, data_patch_guard};
use simee_prototype::events::{EVENT_BUFFER_CAPACITY, EventBuffer, EventFilter, PrototypeEvent};
use simee_prototype::json::{json_equal, parse_strict};
use simee_prototype::patch::{PatchOptions, apply_patch};
use simee_prototype::revisions::{RevisionLimits, Revisions, Shown};
use simee_prototype::{ValidationOptions, validate_spec, validate_value};

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i32>().prop_map(|n| json!(n)),
        // Binary fractions: serde_json's default float parse is not correctly rounded for the rest.
        (-8000..8000i32).prop_map(|n| json!(f64::from(n) / 8.0)),
        ".{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(4, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::btree_map("[a-z~/]{0,5}", inner, 0..6).prop_map(|m| Value::Object(m.into_iter().collect::<Map<_, _>>())),
        ]
    })
}

fn base_spec(data: Value) -> Value {
    json!({
        "id": "p",
        "window": {"placement": {"type": "fullscreen"}},
        "state": {"on": true},
        "data": data,
        "root": {"type": "column", "id": "root", "children": [{"type": "text", "id": "t", "text": "hi"}]}
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn validating_arbitrary_json_never_panics(value in json_value()) {
        let _ = validate_value(&value, &ValidationOptions::default());
        let _ = validate_spec(&value.to_string(), &ValidationOptions::default());
    }

    #[test]
    fn validating_arbitrary_text_never_panics(text in ".{0,80}") {
        let _ = validate_spec(&text, &ValidationOptions::default());
    }

    #[test]
    fn a_spec_that_validates_keeps_validating_when_written_out_and_read_back(data in prop::collection::btree_map("[a-z]{1,4}", json_value(), 0..4)) {
        let spec = base_spec(Value::Object(data.into_iter().collect()));
        if validate_value(&spec, &ValidationOptions::default()).is_ok() {
            prop_assert!(validate_spec(&spec.to_string(), &ValidationOptions::default()).is_ok());
            prop_assert!(validate_spec(&serde_json::to_string_pretty(&spec).unwrap_or_default(), &ValidationOptions::default()).is_ok());
        }
    }

    #[test]
    fn strict_decoding_agrees_with_serialization(value in json_value()) {
        let decoded = parse_strict(&value.to_string()).expect("serialized JSON without duplicates decodes");
        prop_assert!(json_equal(&decoded, &value));
    }

    #[test]
    fn json_equality_is_reflexive_and_ignores_member_order(value in json_value()) {
        prop_assert!(json_equal(&value, &value));
        if let Value::Object(map) = &value {
            let reversed: Map<String, Value> = map.iter().rev().map(|(k, v)| (k.clone(), v.clone())).collect();
            prop_assert!(json_equal(&value, &Value::Object(reversed)));
        }
    }

    #[test]
    fn applying_arbitrary_ops_never_panics_and_never_changes_its_inputs(ops in json_value(), data in json_value()) {
        let spec = base_spec(data);
        let (spec_before, ops_before) = (spec.clone(), ops.clone());
        let first = apply_patch(&spec, &ops, PatchOptions::default());
        prop_assert_eq!(&spec, &spec_before);
        prop_assert_eq!(&ops, &ops_before);
        prop_assert_eq!(first, apply_patch(&spec, &ops, PatchOptions::default()), "deterministic");
    }

    #[test]
    fn adding_a_member_then_removing_it_restores_the_spec(key in "[a-z]{1,6}", value in json_value()) {
        let spec = base_spec(json!({}));
        let path = format!("/data/{key}");
        let ops = json!([{"op": "add", "path": path, "value": value}, {"op": "test", "path": path, "value": value}, {"op": "remove", "path": path}]);
        let restored = apply_patch(&spec, &ops, PatchOptions::default()).expect("add, test and remove");
        prop_assert!(json_equal(&restored, &spec));
    }

    #[test]
    fn a_patch_is_atomic_one_bad_op_changes_nothing(key in "[a-z]{1,6}", value in json_value()) {
        let spec = base_spec(json!({}));
        let ops = json!([{"op": "add", "path": format!("/data/{key}"), "value": value}, {"op": "remove", "path": "/data/missing/deeper"}]);
        let error = apply_patch(&spec, &ops, PatchOptions::default()).expect_err("second op fails");
        prop_assert_eq!(error.path, "ops[1].path");
    }

    #[test]
    fn state_patches_only_accept_scalars_and_never_grow_a_nested_value(value in json_value()) {
        let spec = base_spec(json!({}));
        let ops = json!([{"op": "replace", "path": "/state/on", "value": value}]);
        match apply_patch(&spec, &ops, PatchOptions::default()) {
            Ok(patched) => prop_assert!(!patched["state"]["on"].is_object() && !patched["state"]["on"].is_array() && !patched["state"]["on"].is_null()),
            Err(error) => prop_assert_eq!(error.path, "ops[0].value"),
        }
    }

    #[test]
    fn revisions_stay_ordered_and_within_their_caps(shows in prop::collection::vec((0..4usize, 0..300usize), 1..40), keep in 1..6usize, bytes in 300..3000usize) {
        let mut store = Revisions::new(RevisionLimits { revisions: keep, bytes });
        for (id, pad) in shows {
            let id = format!("p{id}");
            store.record_show(&id, &json!({"id": id, "pad": "x".repeat(pad)}), Shown::default(), 0);
            let kept = store.history(&id, None).expect("the id just shown is kept");
            prop_assert!(kept.len() <= keep);
            prop_assert!(kept.windows(2).all(|w| w[0].revision < w[1].revision));
        }
        let total: usize = store.ids().iter().filter_map(|id| store.history(id, None).ok()).flatten().map(|r| r.bytes).sum();
        let only_latest = store.ids().iter().all(|id| store.history(id, None).map(|h| h.len() == 1).unwrap_or(true));
        prop_assert!(total <= bytes || only_latest || store.ids().len() == 1, "{total} bytes over {bytes}");
    }

    #[test]
    fn events_are_delivered_in_increasing_order_and_never_twice(sequences in prop::collection::vec(0..200u64, 0..120)) {
        let mut buffer = EventBuffer::new();
        for sequence in sequences {
            buffer.push(PrototypeEvent { sequence, kind: "emit".into(), name: None, payload: Value::Null });
            prop_assert!(buffer.status().pending <= EVENT_BUFFER_CAPACITY);
        }
        let mut last = None;
        while let Some(event) = buffer.take(&EventFilter::default()) {
            prop_assert!(last.is_none_or(|l| event.sequence > l));
            last = Some(event.sequence);
        }
        prop_assert_eq!(buffer.status().pending, 0);
    }

    #[test]
    fn a_base_revision_at_or_past_every_write_never_conflicts(writes in prop::collection::vec((0..4usize, 1..1000u64), 0..100)) {
        let mut log = DataWriteLog::new();
        let mut newest = 0;
        for (path, revision) in writes {
            log.record(format!("/data/k{path}"), revision);
            newest = newest.max(revision);
        }
        let patch = vec!["/data".to_owned()];
        prop_assert_eq!(data_patch_guard(Some(&log), &patch, Some(newest)), DataPatchGuard::Ok);
        prop_assert_eq!(data_patch_guard(Some(&log), &patch, None), DataPatchGuard::BaseRevisionRequired);
    }
}
