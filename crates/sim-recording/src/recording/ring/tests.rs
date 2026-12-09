#![allow(clippy::unwrap_used)]

use super::*;

const S: u64 = 1_000_000_000;

fn init() -> Arc<[u8]> {
    Arc::from(vec![0u8; 600])
}

/// A segment from `t` to `t + 2 s` of `bytes`, IDRs each second.
fn seg(t: u64, bytes: usize, init: &Arc<[u8]>) -> Segment {
    Segment { t_ns: t, end_ns: t + 2 * S, idr_t_ns: vec![t, t + S], samples: 60, media: Arc::from(vec![7u8; bytes]), init: init.clone() }
}

/// Feeds `n` segments from `t` 0, with a fixed size or one `size(i)` says.
fn run(ring: &mut Ring, n: u64, size: impl Fn(u64) -> usize) {
    let init = init();
    for i in 0..n {
        ring.push(seg(i * 2 * S, size(i), &init)).unwrap();
    }
}

#[test]
fn an_idle_screen_keeps_the_window_plus_at_most_one_segment() {
    // Heartbeats only: tiny segments, so only time evicts.
    let mut ring = Ring::new(Duration::from_secs(10), DEFAULT_BUDGET);
    run(&mut ring, 100, |_| 200);
    let (t0, t1) = ring.span().unwrap();
    let span = t1 - t0;
    assert!(span > 10 * S && span <= 12 * S, "span {span}");
    assert_eq!(ring.segments(), 6);
    assert_eq!(ring.evicted(), 94);
}

#[test]
fn a_burst_is_held_to_the_budget_plus_one_segment() {
    let budget = 4 << 20;
    let mut ring = Ring::new(Duration::from_secs(60), budget);
    let init = init();
    let mut largest = 0;
    for i in 0..200u64 {
        // A burst every 20 segments: one segment as large as half the budget.
        let size = if i % 20 == 7 { 2 << 20 } else { 300_000 };
        largest = largest.max(size as u64);
        ring.push(seg(i * 2 * S, size, &init)).unwrap();
        assert!(ring.bytes() <= budget + largest, "{} resident after segment {i}", ring.bytes());
    }
    let (t0, t1) = ring.span().unwrap();
    assert!(t1 - t0 < 60 * S, "the budget, not the window, is what evicts here");
}

#[test]
fn one_segment_larger_than_the_budget_stays_alone() {
    let mut ring = Ring::new(Duration::from_secs(60), MIN_BUDGET);
    run(&mut ring, 3, |_| 2 << 20);
    assert_eq!(ring.segments(), 1);
    assert_eq!(ring.span(), Some((4 * S, 6 * S)));
}

#[test]
fn a_segment_that_does_not_start_at_an_idr_is_refused() {
    let mut ring = Ring::new(Duration::from_secs(10), DEFAULT_BUDGET);
    let mut s = seg(0, 10, &init());
    s.idr_t_ns = vec![S];
    assert_eq!(ring.push(s), Err(PushError::NotAtIdr { t_ns: 0 }));
    let mut s = seg(0, 10, &init());
    s.idr_t_ns.clear();
    assert!(ring.push(s).is_err());
    assert_eq!(ring.segments(), 0);
}

#[test]
fn segments_out_of_order_are_refused() {
    let mut ring = Ring::new(Duration::from_secs(10), DEFAULT_BUDGET);
    let init = init();
    ring.push(seg(4 * S, 10, &init)).unwrap();
    assert_eq!(ring.push(seg(2 * S, 10, &init)), Err(PushError::OutOfOrder { t_ns: 2 * S, newest_t_ns: 4 * S }));
}

#[test]
fn every_window_starts_at_an_idr() {
    let mut ring = Ring::new(Duration::from_secs(5), 2 << 20);
    let init = init();
    for i in 0..50u64 {
        ring.push(seg(i * 2 * S, if i % 3 == 0 { 900_000 } else { 50_000 }, &init)).unwrap();
        let snap = ring.snapshot(None).unwrap();
        assert_eq!(snap.segments[0].idr_t_ns[0], snap.t0_ns());
    }
}

#[test]
fn resizing_evicts_at_once_and_arming_twice_changes_nothing() {
    let mut ring = Ring::new(Duration::from_secs(60), DEFAULT_BUDGET);
    run(&mut ring, 40, |_| 1000);
    assert_eq!(ring.segments(), 31);
    let before = ring.snapshot(None).unwrap().segments;
    ring.resize(Duration::from_secs(60), DEFAULT_BUDGET);
    assert_eq!(ring.snapshot(None).unwrap().segments, before, "the same size again is a no-op");
    ring.resize(Duration::from_secs(10), DEFAULT_BUDGET);
    assert_eq!(ring.segments(), 6);
    ring.resize(Duration::from_secs(10), 5000);
    assert_eq!(ring.segments(), 4, "{} bytes: four segments and the init", ring.bytes());
    assert!(ring.bytes() <= 5000 + 1000);
}

#[test]
fn the_init_segment_counts_once_per_change() {
    let mut ring = Ring::new(Duration::from_secs(60), DEFAULT_BUDGET);
    let (a, b) = (init(), init());
    for i in 0..4 {
        ring.push(seg(i * 2 * S, 100, if i < 2 { &a } else { &b })).unwrap();
    }
    assert_eq!(ring.bytes(), 4 * 100 + 2 * 600);
}

#[test]
fn a_snapshot_shares_the_video_and_names_the_window_asked_for() {
    let mut ring = Ring::new(Duration::from_secs(60), DEFAULT_BUDGET);
    run(&mut ring, 10, |i| 100 + i as usize);
    let all = ring.snapshot(None).unwrap();
    assert_eq!((all.t0_ns(), all.t1_ns()), (0, 20 * S));
    assert_eq!(all.video_bytes(), (100..110).sum::<u64>());
    let again = ring.snapshot(None).unwrap();
    assert!(Arc::ptr_eq(&all.segments[3].media, &again.segments[3].media), "no video byte is copied");
    // The last 5 s: from the segment that starts at or before 15 s.
    let five = ring.snapshot(Some(Duration::from_secs(5))).unwrap();
    assert_eq!((five.t0_ns(), five.t1_ns()), (14 * S, 20 * S));
    // More than the ring holds is all of it.
    assert_eq!(ring.snapshot(Some(Duration::from_secs(500))).unwrap().t0_ns(), 0);
}

#[test]
fn an_empty_ring_has_no_snapshot() {
    let mut ring = Ring::new(Duration::from_secs(60), DEFAULT_BUDGET);
    ring.append(Track::Events, 5, b"{\"t\":5}");
    assert!(ring.snapshot(None).is_none());
}

#[test]
fn tracks_follow_the_window_even_when_quiet() {
    let mut ring = Ring::new(Duration::from_secs(10), DEFAULT_BUDGET);
    ring.append(Track::Events, 0, b"{\"t\":0,\"kind\":\"tap\"}");
    ring.append(Track::Network, S as i64, b"{\"t\":1000000000,\"end\":2000000000}");
    assert_eq!((ring.lines(Track::Events), ring.lines(Track::Network)), (1, 1));
    ring.advance(11 * S as i64);
    assert_eq!(ring.lines(Track::Events), 1, "within the window plus a segment");
    ring.advance(14 * S as i64);
    assert_eq!((ring.lines(Track::Events), ring.lines(Track::Network)), (0, 0));
}

#[test]
fn a_track_holds_at_most_its_share_of_the_budget() {
    let budget = 80_000;
    let mut ring = Ring::new(Duration::from_secs(60), budget);
    let line = vec![b'x'; 999];
    for i in 0..1000 {
        ring.append(Track::Logs, i, &line);
    }
    assert!(ring.bytes() <= budget / TRACK_SHARE, "{}", ring.bytes());
    assert_eq!(ring.lines(Track::Logs), 10);
}

#[test]
fn tracks_count_in_the_budget_the_video_answers_to() {
    let budget = 100_000;
    let mut ring = Ring::new(Duration::from_secs(60), budget);
    run(&mut ring, 10, |_| 9_000);
    assert_eq!(ring.segments(), 10);
    let line = vec![b'x'; 999];
    for i in 0..12 {
        ring.append(Track::Events, i, &line);
    }
    assert!(ring.bytes() <= budget, "{}", ring.bytes());
    assert!(ring.segments() < 10);
}

#[test]
fn a_snapshot_carries_every_track() {
    let mut ring = Ring::new(Duration::from_secs(60), DEFAULT_BUDGET);
    run(&mut ring, 2, |_| 10);
    ring.append(Track::Perf, 3, b"{\"t\":3}");
    let snap = ring.snapshot(None).unwrap();
    assert_eq!(snap.tracks.len(), 4);
    let perf = &snap.tracks.iter().find(|(t, _)| *t == Track::Perf).unwrap().1;
    assert_eq!(perf, &vec![(3, b"{\"t\":3}".to_vec())]);
}

#[test]
fn track_names_round_trip() {
    for t in Track::ALL {
        assert_eq!(Track::parse(t.name()), Some(t));
    }
    assert_eq!(Track::parse("audio"), None);
}

fn rebased(line: &str, origin: i64, until: i64) -> Option<String> {
    rebase_line(line.as_bytes(), origin, until).map(|(t, l)| {
        let text = String::from_utf8(l).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["t"], t, "{text}");
        text
    })
}

#[test]
fn a_line_is_moved_onto_the_saved_clock() {
    assert_eq!(rebased(r#"{"t":1500,"kind":"tap"}"#, 1000, 9000).as_deref(), Some(r#"{"t":500,"kind":"tap"}"#));
    assert_eq!(rebased(r#"{"t":1000}"#, 1000, 9000).as_deref(), Some(r#"{"t":0}"#));
    assert_eq!(rebased(r#"{"t":999,"kind":"tap"}"#, 1000, 9000), None, "before the origin");
    assert_eq!(rebased(r#"{"t":9001}"#, 1000, 9000), None, "after the end");
    assert_eq!(rebased(r#"{"kind":"tap","t":1500}"#, 1000, 9000), None, "`t` isn't first");
}

#[test]
fn a_flow_open_at_the_origin_is_clipped() {
    assert_eq!(rebased(r#"{"t":1200,"end":1800,"host":"a"}"#, 1000, 9000).as_deref(), Some(r#"{"t":200,"end":800,"host":"a"}"#));
    assert_eq!(
        rebased(r#"{"t":500,"end":1800,"host":"a"}"#, 1000, 9000).as_deref(),
        Some(r#"{"t":0,"end":800,"clipped":true,"host":"a"}"#)
    );
    assert_eq!(rebased(r#"{"t":500,"end":1800}"#, 1000, 9000).as_deref(), Some(r#"{"t":0,"end":800,"clipped":true}"#));
    assert_eq!(
        rebased(r#"{"t":500,"end":1800,"clipped":true}"#, 1000, 9000).as_deref(),
        Some(r#"{"t":0,"end":800,"clipped":true}"#),
        "clipped once"
    );
    assert_eq!(rebased(r#"{"t":100,"end":900}"#, 1000, 9000), None, "over before the origin");
}
