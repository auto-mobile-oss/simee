use serde_json::json;

use super::*;

#[test]
fn an_entry_keeps_the_name_and_a_redacted_summary_not_the_action() {
    let mut log = ActionLog::default();
    log.record(10, "Select(\"A1\")", 250, Some(true), false);
    log.record(11, "Share(Start(\"token=abc123secret\"))", 90, Some(false), false);
    let e: Vec<&ActionEntry> = log.iter().collect();
    assert_eq!((e[0].name.as_str(), e[0].summary.as_str()), ("Select", "Select(\"A1\")"));
    assert_eq!(e[1].name, "Share");
    assert!(!e[1].summary.contains("abc123secret"), "{}", e[1].summary);
    assert_eq!((e[0].seq, e[1].seq), (0, 1));
}

#[test]
fn the_ring_is_bounded_and_counts_what_it_dropped() {
    let mut log = ActionLog::new(3);
    for i in 0..5 {
        log.record(i, "Refresh", 1, None, false);
    }
    assert_eq!((log.len(), log.dropped(), log.next_seq()), (3, 2, 5));
    assert_eq!(log.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3, 4]);
}

#[test]
fn a_long_summary_is_cut_by_characters() {
    let s = summarize(&format!("Select(\"{}\")", "é".repeat(400)));
    assert_eq!(s.chars().count(), MAX_SUMMARY + 1);
    assert!(s.ends_with('…'));
}

#[test]
fn the_snapshot_has_the_newest_entries_the_gate_and_the_visible_change_counts() {
    let mut log = ActionLog::default();
    log.record(1, "Refresh", 5, Some(true), false);
    log.record(2, "Refresh", 6, Some(false), false);
    log.record(3, "Rotate", 7, None, true);
    log.set_gate(true, &["Boot(\"B2\")".to_owned()], 3);
    let v = log.snapshot(2);
    assert_eq!(v["actions"].as_array().map(Vec::len), Some(2));
    assert_eq!(v["actions"][0]["seq"], 1);
    assert_eq!(v["actions"][1]["stepped"], true);
    assert!(v["actions"][0].get("stepped").is_none());
    assert_eq!(v["actions"][1]["changed"], json!(null));
    assert_eq!((v["measured"].as_u64(), v["unchanged"].as_u64()), (Some(2), Some(1)));
    assert_eq!(v["gate"], json!({"paused": true, "held": ["Boot(\"B2\")"], "overflowed": 3}));
    assert_eq!(v["ring"]["len"], 3);
}

#[test]
fn the_digest_tells_equal_state_from_changed_state() {
    let a = json!({"selected": "A1", "panes": ["x"]});
    assert_eq!(digest(&a), digest(&a.clone()));
    assert_ne!(digest(&a), digest(&json!({"selected": "B2", "panes": ["x"]})));
}

#[test]
fn not_paused_everything_goes_out_in_order() {
    let mut g = Gate::default();
    assert_eq!(g.admit([1, 2, 3]), [(1, false), (2, false), (3, false)]);
    assert_eq!(g.held_len(), 0);
}

#[test]
fn paused_holds_and_step_runs_exactly_the_oldest() {
    let mut g = Gate::default();
    g.pause();
    assert!(g.admit([1, 2, 3]).is_empty());
    assert_eq!(g.held().copied().collect::<Vec<_>>(), [1, 2, 3]);
    assert!(g.step());
    assert_eq!(g.admit([4]), [(1, true)]);
    assert_eq!(g.held().copied().collect::<Vec<_>>(), [2, 3, 4]);
    // Without a press, the next poll runs nothing.
    assert!(g.admit([]).is_empty());
}

#[test]
fn step_asks_for_no_more_than_is_held_and_does_nothing_unpaused() {
    let mut g: Gate<u8> = Gate::default();
    assert!(!g.step());
    g.pause();
    assert!(!g.step(), "nothing held");
    g.admit([7]);
    assert!(g.step());
    assert!(!g.step(), "the one held item is already asked for");
    assert_eq!(g.admit([]), [(7, true)]);
}

#[test]
fn two_presses_run_two_in_order() {
    let mut g = Gate::default();
    g.pause();
    g.admit([1, 2, 3]);
    assert!(g.step() && g.step());
    assert_eq!(g.admit([]), [(1, true), (2, true)]);
}

#[test]
fn resume_lets_all_held_items_out_in_order_with_the_new_ones() {
    let mut g = Gate::default();
    g.pause();
    g.admit([1, 2]);
    g.step();
    g.resume();
    assert_eq!(g.admit([3]), [(1, false), (2, false), (3, false)]);
    assert!(!g.is_paused());
}

#[test]
fn the_state_tree_is_redacted_by_key_and_by_shape() {
    let tree = json!({"share": {"token": "hunter2", "url": "http://x/?a=1"}, "list": ["ok", "Bearer abcdef123456"], "n": 3});
    let out = redact_tree(&tree);
    let text = out.to_string();
    assert!(!text.contains("hunter2") && !text.contains("abcdef123456"), "{text}");
    assert_eq!(out["n"], 3);
    assert_eq!(out["list"][0], "ok");
}

#[test]
fn a_queue_that_refills_while_paused_is_bounded_and_counts_what_it_dropped() {
    let mut g = Gate::default();
    g.pause();
    for i in 0..(MAX_HELD + 25) {
        g.admit([i]);
    }
    assert_eq!((g.held_len(), g.overflowed()), (MAX_HELD, 25));
    assert_eq!(g.held().next(), Some(&0), "the oldest are kept, in order");
    g.resume();
    assert_eq!(g.admit([]).len(), MAX_HELD);
    assert_eq!(g.admit([1]), [(1, false)], "unpaused, nothing is dropped");
}
