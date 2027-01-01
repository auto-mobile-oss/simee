#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use serde_json::json;

use super::*;
use crate::recording::events::{Event, Flow, Sample};
use crate::recording::manifest::Attachment;

const S: u64 = 1_000_000_000;

fn event(t: u64, d: u64, track: &str, ok: bool) -> Event {
    Event { t: t as i64, d_ns: Some(d as i64), track: track.into(), kind: "x".into(), src: "api".into(), args: json!({}), ok: Some(ok) }
}

fn attachment(t0_ns: u64, t1_ns: u64) -> Attachment {
    Attachment {
        name: "trace".into(),
        path: "attachments/trace".into(),
        kind: "perfetto".into(),
        t0_ns,
        t1_ns,
        record_id: None,
        extra: Default::default(),
    }
}

/// `rows` rows over ten seconds, in every lane but the signposts; every third event lasts to the end.
fn busy(rows: u64) -> Data {
    let mut d = Data::default();
    for i in 0..rows {
        let t = i * (10 * S / rows);
        let long = if i % 3 == 0 { 10 * S - t } else { 0 };
        match i % 8 {
            0 => d.push_event(&event(t, long, "input", i % 5 > 0)),
            1 => d.push_event(&event(t, long, "device", i % 7 > 0)),
            2 => d.push_event(&event(t, long, "app", i % 11 > 0)),
            3 | 4 => d.push_flow(&Flow {
                t: t as i64,
                end: (t + long) as i64,
                method: "GET".into(),
                url: "https://example.test".into(),
                status: [Some(200), Some(301), Some(404), Some(500), None][(i % 5) as usize],
                bytes_in: 0,
                bytes_out: 0,
                ttfb_ms: None,
                http_version: None,
                headers: Default::default(),
            }),
            5 => d.push_sample(&Sample { t: t as i64, m: PERF_METRICS[(i / 8 % 4) as usize].into(), v: (i * 7919 % 1000) as f64 }),
            _ => d.push_log(t as i64, if i % 9 == 0 { "E" } else { "I" }),
        }
    }
    for i in 0..5_000 {
        d.push_attachment(&attachment(i, 10 * S));
    }
    d.finish();
    d
}

fn drawn(view: &View, data: &Data, hidden: &[Track], theme: &Theme) -> List {
    let mut list = List::default();
    list.draw(view, data, &lanes::layout(hidden, theme.gap), theme);
    list
}

#[test]
fn a_lane_of_dots_and_a_bar_is_drawn_from_the_top_left_of_the_ruler() {
    let mut d = Data::default();
    d.push_event(&event(5 * S, 0, "input", true));
    d.push_event(&event(5 * S, 0, "input", false));
    d.push_event(&event(6 * S, 0, "input", true));
    d.push_event(&event(2 * S, S, "input", true));
    d.finish();
    let hidden: Vec<Track> = Track::ALL.into_iter().filter(|t| *t != Track::Input).collect();
    let list = drawn(&View::new(10 * S, 100.0), &d, &hidden, &Theme::default());
    assert_eq!(list.size, [100.0, 32.0]);
    let dot = |x, width, tone| Shape::Mark { from: [x, 24.0], to: [x, 24.0], width, role: Role::Dot(Track::Input, tone) };
    let label = |x: f32, text: &str| Shape::Text { at: [x + 3.0, 0.0, 97.0 - x, 16.0], text: text.into(), role: Role::Label };
    let tick = |x| Shape::Line { from: [x, 11.0], to: [x, 32.0], width: 1.0, role: Role::Tick };
    assert_eq!(
        list.shapes,
        [
            tick(0.0),
            tick(100.0),
            Shape::Line { from: [0.0, 15.5], to: [100.0, 15.5], width: 1.0, role: Role::Ruler },
            Shape::Rect { at: [20.0, 20.0, 10.0, 8.0], role: Role::Bar(Track::Input, Tone::Plain) },
            dot(50.5, 7.0, Tone::Failed),
            dot(60.5, 5.0, Tone::Plain),
            label(0.0, "0:00"),
        ]
    );
}

/// A lane alone, by its role: other lanes' shapes are the tests' above and below.
#[test]
fn logs_metrics_and_attachments_have_their_shapes() {
    let mut d = Data::default();
    d.push_log(S as i64, "E");
    d.push_log((2 * S) as i64, "I");
    for (t, v) in [(0, 0.0), (S, 10.0), (S + 1, 5.0)] {
        d.push_sample(&Sample { t: t as i64, m: "cpu.pct".into(), v });
    }
    d.push_sample(&Sample { t: 0, m: "frames.fps".into(), v: 60.0 });
    d.push_attachment(&attachment(0, 5 * S));
    d.push_attachment(&attachment(6 * S, 7 * S));
    d.finish();
    let view = View::new(10 * S, 100.0);
    let of = |list: &List, role: Role| list.shapes.iter().filter(|s| s.role() == role).cloned().collect::<Vec<_>>();

    let list = drawn(&view, &d, &[], &Theme::default());
    assert_eq!((of(&list, Role::Lines).len(), of(&list, Role::Error).len()), (2, 1));
    assert!(matches!(&of(&list, Role::Metric(0))[..], [Shape::Mark { width: 3.0, .. }]), "one sample is a dot");
    let line = of(&list, Role::Metric(2));
    let [Shape::Path { points, .. }] = &line[..] else { panic!("{line:?}") };
    assert_eq!(list.points[points.clone()].iter().map(|p| p[0]).collect::<Vec<_>>(), [0.5, 10.5]);
    assert_eq!(of(&list, Role::Spread(2)).len(), 1, "two samples in a column");
    assert_eq!((of(&list, Role::Attachment).len(), of(&list, Role::AttachmentStart).len()), (2, 2));
    assert_eq!(of(&list, Role::AttachmentName), []);

    // Names are the web's, where there is room.
    let list = drawn(&view, &d, &[], &Theme { names: true, ..Theme::default() });
    let names = of(&list, Role::AttachmentName);
    let [Shape::Text { at: [x, _, w, _], text, .. }] = &names[..] else { panic!("{names:?}") };
    assert_eq!((*x, *w, text.as_str()), (6.0, 38.0, "trace"));
}

#[test]
fn a_theme_moves_the_shapes_with_its_sizes() {
    let mut d = busy(800);
    d.attachments.clear();
    let view = View::new(10 * S, 300.0);
    let web = Theme { ruler: 24.0, tick: 6.0, gap: 0.0, dot: 3.0, bar: 0.6, ..Theme::default() };
    let places = [Lane { track: Track::Video, y: 0.0, h: 24.0 }, Lane { track: Track::App, y: 24.0, h: 30.0 }];
    let mut list = List::default();
    list.draw(&view, &d, &places, &web);
    assert_eq!(list.size, [300.0, 78.0]);
    let at = |role: Role| list.shapes.iter().find(|s| s.role() == role).unwrap();
    assert_eq!(at(Role::Video), &Shape::Rect { at: [0.0, 27.0, 300.0, 18.0], role: Role::Video });
    let bar = list.shapes.iter().find_map(|s| match s {
        Shape::Rect { at, role: Role::Bar(Track::App, _) } => Some(*at),
        _ => None,
    });
    let [_, y, _, h] = bar.unwrap();
    assert!((y - 54.0).abs() < 1e-3 && (h - 18.0).abs() < 1e-3, "{bar:?}");
}

/// The list's length follows the width: at most a shape for each column and tone of a row.
#[test]
fn a_hundred_thousand_rows_make_no_more_shapes_than_columns_and_tones() {
    let data = busy(100_000);
    for width in [50.0, 700.0] {
        let mut view = View::new(10 * S, width);
        for _ in 0..4 {
            let list = drawn(&view, &data, &[], &Theme { names: true, ..Theme::default() });
            let mut each: HashMap<Role, usize> = HashMap::new();
            list.shapes.iter().for_each(|s| *each.entry(s.role()).or_default() += 1);
            for (role, n) in each {
                let rows = match role {
                    Role::Bar(Track::Network, _) => FLOW_ROWS,
                    Role::Attachment | Role::AttachmentStart | Role::AttachmentName => lanes::MAX_BARS,
                    _ => 1,
                };
                assert!(n <= rows * view.columns(), "{role:?}: {n} shapes over {width} columns");
            }
            assert!(list.points.len() <= PERF_METRICS.len() * view.columns());
            view.zoom(5.0, width / 3.0);
        }
    }
}

#[test]
fn the_playhead_the_range_and_the_pointer_are_a_list_of_their_own() {
    let view = View::new(10 * S, 100.0);
    let places = lanes::layout(&[], 2.0);
    let theme = Theme::default();
    let mut list = List::default();
    let mut roles = |over: Over| {
        list.draw_over(&view, &over, &places, &theme);
        list.shapes.iter().map(Shape::role).collect::<Vec<_>>()
    };
    assert_eq!(roles(Over::default()), [Role::Playhead, Role::Playhead]);
    let all = Over { t_ns: 5 * S, range: Some((S, 2 * S)), pointer: Some(3.0) };
    assert_eq!(roles(all), [Role::Range, Role::Pointer, Role::Playhead, Role::Playhead]);
    let empty = Over { range: Some((S, S)), ..all };
    assert_eq!(roles(empty), [Role::Pointer, Role::Playhead, Role::Playhead]);
    let mut zoomed = view;
    zoomed.show_range(8 * S, 9 * S);
    list.draw_over(&zoomed, &all, &places, &theme);
    assert_eq!(list.shapes.iter().map(Shape::role).collect::<Vec<_>>(), [Role::Pointer], "both are off screen");
}

#[test]
fn the_playhead_leaves_the_rulers_labels_free() {
    let (theme, mut list) = (Theme::default(), List::default());
    list.draw_over(&View::new(10 * S, 100.0), &Over { t_ns: 5 * S, ..Over::default() }, &lanes::layout(&[], 2.0), &theme);
    let top = |s: &Shape| match s {
        Shape::Line { from, .. } => from[1],
        Shape::Mark { from, width, .. } => from[1] - width / 2.0,
        _ => 0.0,
    };
    // The labels stand in the ruler's middle, up to 11 points high.
    assert!(list.shapes.iter().all(|s| top(s) >= theme.ruler - 4.0), "{:?}", list.shapes);
}

/// What a scrub costs: `cargo test -p simee-recording --release -- --ignored draw_cost --nocapture`.
#[test]
#[ignore = "a measurement"]
fn draw_cost() {
    let data = busy(100_000);
    let (places, theme, mut list) = (lanes::layout(&[], 2.0), Theme::default(), List::default());
    for width in [800.0, 1600.0] {
        let view = View::new(10 * S, width);
        let start = std::time::Instant::now();
        (0..200).for_each(|_| list.draw(&view, &data, &places, &theme));
        println!("100,000 rows, {width} columns: {:?} per draw, {} shapes", start.elapsed() / 200, list.shapes.len());
    }
}

/// A manifest may say any length. The ruler near the last nanosecond once wrapped round and never ended.
#[test]
fn a_recording_as_long_as_time_goes_is_drawn() {
    let mut d = Data::default();
    d.push_event(&event(i64::MAX as u64, 0, "input", true));
    d.push_attachment(&attachment(u64::MAX - 1, u64::MAX));
    d.push_attachment(&attachment(0, u64::MAX));
    d.finish();
    for width in [1.0, 600.0, f32::INFINITY] {
        let mut view = View::new(u64::MAX, width);
        for _ in 0..4 {
            let list = drawn(&view, &d, &[], &Theme::default());
            let ticks = list.shapes.iter().filter(|s| s.role() == Role::Tick).count();
            assert!(ticks <= view.columns() / 72 + 2, "{ticks} ticks in {view:?}");
            let mut over = List::default();
            let last = Over { t_ns: u64::MAX, range: Some((0, u64::MAX)), pointer: None };
            over.draw_over(&view, &last, &lanes::layout(&[], 2.0), &Theme::default());
            assert!(over.shapes.iter().any(|s| s.role() == Role::Playhead), "{view:?}");
            view.zoom(1e4, view.width());
            view.reveal(u64::MAX);
        }
    }
}

#[test]
fn the_playhead_at_the_end_is_drawn_on_a_width_with_a_fraction() {
    let mut list = List::default();
    for width in [100.6, 0.4, 1.0, 1234.999] {
        let view = View::new(10 * S, width);
        list.draw_over(&view, &Over { t_ns: 10 * S, ..Over::default() }, &lanes::layout(&[], 2.0), &Theme::default());
        assert!(!list.shapes.is_empty(), "{width}");
    }
}

#[test]
fn samples_as_far_apart_as_numbers_go_have_points() {
    for (a, b) in [(-1e308, 1e308), (f64::MIN, f64::MAX), (0.0, 5e-324)] {
        let mut d = Data::default();
        for (t, v) in [(0, a), (1, b), (5 * S as i64, b)] {
            d.push_sample(&Sample { t, m: "cpu.pct".into(), v });
        }
        d.finish();
        let list = drawn(&View::new(10 * S, 100.0), &d, &[], &Theme::default());
        assert_eq!(list.points.len(), 2);
        assert!(list.points.iter().flatten().all(|n| (0.0..=list.size[1]).contains(n)), "{:?}", list.points);
    }
}
