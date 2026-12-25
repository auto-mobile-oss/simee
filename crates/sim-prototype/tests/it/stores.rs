//! The revision store, the event buffers and the conflict answers.

use serde_json::json;
use simee_prototype::conflict::{DataPatchGuard, DataWriteLog, data_patch_guard, parse_patch_reply, paths_overlap};
use simee_prototype::events::{EVENT_BUFFER_CAPACITY, EventBuffer, EventBuffers, EventFilter, EventKey, PrototypeEvent};
use simee_prototype::revisions::{Operation, Patched, Platform, RevisionError, RevisionEvent, RevisionLimits, Revisions, Shown, Variant};

fn spec(id: &str, pad: usize) -> serde_json::Value {
    json!({"id": id, "pad": "x".repeat(pad)})
}

fn shown() -> Shown {
    Shown::default()
}

#[test]
fn the_first_show_is_revision_one_and_a_reshow_never_rewinds_the_counter() {
    let mut store = Revisions::default();
    let shows = [("a", 1), ("a", 2), ("b", 1), ("a", 3)];
    for (id, expected) in shows {
        store.record_show(id, &spec(id, 0), shown(), 0);
        assert_eq!(store.revision(id, None, None).expect("kept").revision, expected, "{id}");
    }
    assert_eq!(store.ids(), vec!["a", "b"]);
}

#[test]
fn a_landed_patch_adds_a_revision_with_the_device_revision_it_reported() {
    let mut store = Revisions::default();
    store.record_show("a", &spec("a", 0), Shown { platform: Some(Platform::Android), ..shown() }, 10);
    let events = store.record_patch("a", &spec("a", 1), Patched { device_revision: Some(7), ..Patched::default() }, 20);
    assert_eq!(events, vec![RevisionEvent::Revision { id: "a".into(), revision: 2 }]);
    let latest = store.revision("a", None, None).expect("latest");
    assert_eq!((latest.operation, latest.device_revision, latest.time_ms), (Operation::Patch, Some(7), 20));
}

#[test]
fn only_the_newest_revisions_are_kept_and_an_evicted_one_says_so() {
    let mut store = Revisions::new(RevisionLimits { revisions: 3, ..RevisionLimits::default() });
    for _ in 0..5 {
        store.record_show("a", &spec("a", 0), shown(), 0);
    }
    let kept: Vec<u64> = store.history("a", None).expect("history").iter().map(|r| r.revision).collect();
    assert_eq!(kept, vec![3, 4, 5]);
    assert_eq!(
        store.revision("a", Some(1), None).expect_err("evicted").to_string(),
        "Revision 1 of prototype \"a\" was evicted; the oldest kept revision is 3. Kept revisions: 3, 4, 5."
    );
    assert_eq!(
        store.revision("a", Some(9), None).expect_err("never existed").to_string(),
        "Prototype \"a\" has no revision 9. Kept revisions: 3, 4, 5 (latest 5)."
    );
    assert!(matches!(store.revision("zzz", None, None), Err(RevisionError::UnknownPrototype { .. })));
}

#[test]
fn the_byte_cap_prunes_old_revisions_then_whole_least_recent_ids_but_never_the_current_one() {
    let one = serde_json::to_string(&spec("a", 100)).expect("json").len();
    let mut store = Revisions::new(RevisionLimits { revisions: 20, bytes: one * 3 });
    store.record_show("a", &spec("a", 100), shown(), 0);
    store.record_show("a", &spec("a", 100), shown(), 0);
    store.record_show("b", &spec("b", 100), shown(), 0);
    // Over the cap: a's oldest goes first, and a is reported as pruned.
    let events = store.record_show("b", &spec("b", 100), shown(), 0);
    assert!(events.contains(&RevisionEvent::Pruned { id: "a".into() }), "{events:?}");
    assert_eq!(store.history("a", None).expect("a").len(), 1);
    let events = store.record_show("c", &spec("c", 100), shown(), 0);
    assert!(events.contains(&RevisionEvent::Pruned { id: "b".into() }), "{events:?}");
    // Only latest revisions remain: the least recently revised id is dropped whole.
    let events = store.record_show("d", &spec("d", 100), shown(), 0);
    assert!(events.contains(&RevisionEvent::Evicted { id: "a".into() }), "{events:?}");
    assert!(store.history("d", None).is_ok());
    assert!(matches!(store.history("a", None), Err(RevisionError::UnknownPrototype { .. })));
    // A later show of an evicted id continues its numbering.
    store.record_show("a", &spec("a", 100), shown(), 0);
    assert_eq!(store.revision("a", None, None).expect("a").revision, 3);
}

#[test]
fn a_session_sees_only_the_revisions_it_produced() {
    let mut store = Revisions::default();
    store.record_show("a", &spec("a", 0), Shown { session: Some("s1".into()), ..shown() }, 0);
    store.record_show("a", &spec("a", 1), Shown { session: Some("s2".into()), ..shown() }, 0);
    assert_eq!(store.revision("a", None, Some("s1")).expect("own").revision, 1);
    assert_eq!(
        store.revision("a", Some(2), Some("s1")).expect_err("other").to_string(),
        "Revision 2 of prototype \"a\" was produced by another MCP session. Kept revisions of session \"s1\": 1."
    );
    assert!(matches!(store.revision("a", None, Some("s3")), Err(RevisionError::NoSessionRevision { .. })));
    assert_eq!(store.history("a", Some("s2")).expect("s2").len(), 1);
}

#[test]
fn a_show_states_its_variant_afresh() {
    let mut store = Revisions::default();
    let variant = Variant { group: "g".into(), label: "A".into() };
    store.record_show("a", &spec("a", 0), Shown { variant: Some(variant.clone()), ..shown() }, 0);
    store.record_patch("a", &spec("a", 1), Patched::default(), 0);
    assert_eq!(store.revision("a", None, None).expect("latest").variant, Some(variant));
    store.record_show("a", &spec("a", 2), shown(), 0);
    assert_eq!(store.revision("a", None, None).expect("latest").variant, None);
}

fn event(sequence: u64, kind: &str, name: Option<&str>) -> PrototypeEvent {
    PrototypeEvent { sequence, kind: kind.into(), name: name.map(str::to_owned), payload: json!({}) }
}

#[test]
fn events_are_delivered_once_in_order_and_duplicates_and_late_arrivals_are_dropped() {
    let mut buffer = EventBuffer::new();
    assert!(buffer.push(event(1, "emit", Some("a"))));
    assert!(buffer.push(event(3, "emit", Some("b"))));
    assert!(!buffer.push(event(3, "emit", Some("b"))), "duplicate");
    assert!(!buffer.push(event(2, "emit", Some("late"))), "late");
    let by_name = EventFilter { name: Some("b".into()), ..EventFilter::default() };
    assert_eq!(buffer.take(&by_name).map(|e| e.sequence), Some(3));
    assert_eq!(buffer.take(&by_name), None, "delivered once");
    assert_eq!(buffer.status().pending, 1, "the unmatched event stays pending");
    let after = EventFilter { after_sequence: Some(1), ..EventFilter::default() };
    assert_eq!(buffer.take(&after), None);
    assert_eq!(buffer.take(&EventFilter::default()).map(|e| e.sequence), Some(1));
}

#[test]
fn an_unknown_kind_raises_the_high_water_mark_but_is_never_delivered() {
    let mut buffer = EventBuffer::new();
    assert!(!buffer.push(event(5, "from_a_newer_device", None)));
    assert_eq!(buffer.status().last_sequence, Some(5));
    assert!(!buffer.push(event(5, "emit", None)));
    assert_eq!(buffer.status().pending, 0);
}

#[test]
fn overflow_drops_the_oldest_and_counts_it() {
    let mut buffer = EventBuffer::new();
    for sequence in 1..=(EVENT_BUFFER_CAPACITY as u64 + 3) {
        assert!(buffer.push(event(sequence, "emit", None)));
    }
    let status = buffer.status();
    assert_eq!((status.pending, status.dropped), (EVENT_BUFFER_CAPACITY, 3));
    assert_eq!(buffer.take(&EventFilter::default()).map(|e| e.sequence), Some(4));
}

#[test]
fn a_new_epoch_forgets_the_sequence_but_keeps_the_dropped_count() {
    let mut buffer = EventBuffer::new();
    for sequence in 1..=(EVENT_BUFFER_CAPACITY as u64 + 1) {
        buffer.push(event(sequence, "emit", None));
    }
    buffer.advance_to(500);
    // A report older than the events already seen does not rewind them.
    buffer.advance_to(3);
    assert_eq!(buffer.status().last_sequence, Some(500));
    buffer.start_epoch();
    let status = buffer.status();
    assert_eq!((status.pending, status.last_sequence, status.dropped), (0, None, 1));
    assert!(buffer.push(event(1, "emit", None)));
    buffer.clear();
    assert_eq!(buffer.status().last_sequence, Some(1), "clear keeps the high-water mark");
}

#[test]
fn each_session_device_and_prototype_has_its_own_buffer() {
    let key = |session: Option<&str>, device: &str, prototype: &str| EventKey {
        session: session.map(str::to_owned),
        device: device.into(),
        prototype: prototype.into(),
    };
    let mut buffers = EventBuffers::new();
    buffers.buffer(&key(None, "d1", "p")).push(event(1, "emit", None));
    buffers.buffer(&key(Some("s"), "d1", "p")).push(event(1, "emit", None));
    buffers.buffer(&key(None, "d2", "p")).push(event(1, "emit", None));
    assert_eq!(buffers.len(), 3);
    assert_eq!(buffers.get(&key(None, "d1", "p")).map(|b| b.status().pending), Some(1));
    assert!(buffers.release(&key(None, "d1", "p")).is_some());
    assert!(buffers.get(&key(None, "d1", "p")).is_none());
}

#[test]
fn a_data_patch_needs_a_base_revision_once_the_device_wrote_and_conflicts_on_overlap() {
    let paths = |p: &[&str]| p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(data_patch_guard(None, &paths(&["/data/a"]), None), DataPatchGuard::Ok, "no device write yet");
    let mut log = DataWriteLog::new();
    log.record("/data/orders/0/title", 5);
    log.record("/data/count", 7);
    assert_eq!(data_patch_guard(Some(&log), &paths(&[]), None), DataPatchGuard::Ok, "no data ops");
    assert_eq!(data_patch_guard(Some(&log), &paths(&["/data/a"]), None), DataPatchGuard::BaseRevisionRequired);
    assert_eq!(data_patch_guard(Some(&log), &paths(&["/data/other"]), Some(0)), DataPatchGuard::Ok);
    assert_eq!(
        data_patch_guard(Some(&log), &paths(&["/data/orders"]), Some(4)),
        DataPatchGuard::Conflict { revision: 7, paths: paths(&["/data/orders/0/title"]) }
    );
    assert_eq!(data_patch_guard(Some(&log), &paths(&["/data/orders"]), Some(5)), DataPatchGuard::Ok, "saw the write");
    assert_eq!(
        data_patch_guard(Some(&log), &paths(&["/data"]), Some(6)),
        DataPatchGuard::Conflict { revision: 7, paths: paths(&["/data/count"]) },
        "the whole document overlaps everything"
    );
}

#[test]
fn a_base_older_than_the_forgotten_writes_cannot_be_shown_safe() {
    let mut log = DataWriteLog::new();
    for revision in 1..=70 {
        log.record(format!("/data/k{revision}"), revision);
    }
    let patch = vec!["/data/unrelated".to_owned()];
    assert_eq!(data_patch_guard(Some(&log), &patch, Some(3)), DataPatchGuard::Conflict { revision: 70, paths: patch.clone() });
    assert_eq!(data_patch_guard(Some(&log), &patch, Some(10)), DataPatchGuard::Ok);
}

#[test]
fn pointer_overlap_compares_unescaped_tokens() {
    assert!(paths_overlap("/data/a~1b", "/data/a~1b/c"));
    assert!(!paths_overlap("/data/a~1b", "/data/a/b"));
    assert!(paths_overlap("/data", "/data/x"));
}

#[test]
fn a_patch_reply_keeps_each_well_formed_field_on_its_own() {
    let reply = json!({"revision": 4, "conflict": {"revision": 6, "state": {"on": true, "n": 2}, "data": ["/data/a"]}});
    let fields = parse_patch_reply(&reply);
    assert_eq!(fields.revision, Some(4));
    let conflict = fields.conflict.expect("conflict");
    assert_eq!((conflict.revision, conflict.data), (6, Some(vec!["/data/a".to_owned()])));
    let bad_conflict = json!({"revision": 4, "conflict": {"revision": -1, "state": {}}});
    let fields = parse_patch_reply(&bad_conflict);
    assert_eq!((fields.revision, fields.conflict), (Some(4), None));
    let bad_state = json!({"conflict": {"revision": 1, "state": {"bad key": 1}}});
    assert_eq!(parse_patch_reply(&bad_state).conflict, None);
    let extra = json!({"conflict": {"revision": 1, "state": {}, "extra": 1}});
    assert_eq!(parse_patch_reply(&extra).conflict, None, "strict object");
    assert_eq!(parse_patch_reply(&json!({"revision": 1.5})).revision, None);
    assert_eq!(parse_patch_reply(&json!("nope")).revision, None);
}
