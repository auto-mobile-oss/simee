#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;
use crate::recording::events::{Event, Flow, Sample};
use crate::recording::manifest::Attachment;

const MS: u64 = 1_000_000;
const S: u64 = 1_000_000_000;

fn event(t: u64, d: Option<u64>, track: &str, kind: &str, ok: Option<bool>) -> Event {
    Event { t: t as i64, d_ns: d.map(|d| d as i64), track: track.into(), kind: kind.into(), src: "api".into(), args: json!({"x": 1}), ok }
}

fn flow(t: u64, end: u64, status: Option<u16>) -> Flow {
    Flow {
        t: t as i64,
        end: end as i64,
        method: "GET".into(),
        url: "https://example.test/a".into(),
        status,
        bytes_in: 0,
        bytes_out: 0,
        ttfb_ms: None,
        http_version: None,
        headers: Default::default(),
    }
}

/// Ten seconds over 100 columns: each column is 100 ms.
fn fixture() -> (View, Data) {
    let mut d = Data::default();
    // Input: two taps in column 5, one in column 20, and a swipe across columns 30 to 34.
    d.push_event(&event(500 * MS, None, "input", "tap", Some(true)));
    d.push_event(&event(550 * MS, None, "input", "tap", Some(true)));
    d.push_event(&event(2 * S, None, "input", "tap", Some(false)));
    d.push_event(&event(3 * S, Some(500 * MS), "input", "swipe", Some(true)));
    // App: a launch and a crash in column 40.
    d.push_event(&event(4 * S, None, "app", "launch", Some(true)));
    d.push_event(&event(4 * S + 10 * MS, None, "app", "crash", None));
    d.push_event(&event(6 * S, None, "device", "rotate", Some(true)));
    let mut marker = event(9 * S, None, "marker", "marker", None);
    marker.args = json!({"label": "checkout"});
    d.push_event(&marker);
    // Network, pushed out of order as flows are written at completion.
    d.push_flow(&flow(5 * S, 5 * S + 300 * MS, Some(500)));
    d.push_flow(&flow(S, S + 200 * MS, Some(200)));
    d.push_flow(&flow(S + 100 * MS, S + 400 * MS, Some(404)));
    d.push_flow(&flow(7 * S, 7 * S, None));
    // Logs: ten lines in column 10, two of them errors; one warning in column 80.
    for i in 0..10 {
        d.push_log((S + i * MS) as i64, if i < 2 { "E" } else { "I" });
    }
    d.push_log((8 * S) as i64, "W");
    for (t, v) in [(0, 60.0), (S, 58.0), (2 * S, 30.0), (2 * S + 50 * MS, 40.0), (9 * S, 60.0)] {
        d.push_sample(&Sample { t: t as i64, m: "frames.fps".into(), v });
    }
    d.push_attachment(&Attachment {
        name: "trace.perfetto-trace".into(),
        path: "attachments/trace.perfetto-trace".into(),
        kind: "perfetto".into(),
        t0_ns: 2 * S,
        t1_ns: 4 * S,
        record_id: Some("r1".into()),
        extra: Default::default(),
    });
    d.finish();
    (View::new(10 * S, 100.0), d)
}

#[test]
fn time_and_x_map_both_ways_over_the_view() {
    let v = View::new(10 * S, 100.0);
    assert_eq!(v.columns(), 100);
    assert_eq!(v.x_of(5 * S), 50.0);
    assert_eq!(v.t_at(25.0), 2_500 * MS);
    assert_eq!(v.t_at(-5.0), 0, "clamped to the view");
    assert_eq!(v.t_at(500.0), 10 * S);
    assert_eq!(v.edge(0), 0);
    assert_eq!(v.edge(100), 10 * S);
    assert_eq!(v.column_of(99 * MS), Some(0));
    assert_eq!(v.column_of(100 * MS), Some(1));
    assert_eq!(v.column_of(10 * S), None, "the end is past the last column");
    assert_eq!(View::new(0, 0.0).columns(), 1, "an empty recording still has a column");
}

#[test]
fn zoom_keeps_the_time_under_the_pointer_and_stays_in_the_recording() {
    let mut v = View::new(10 * S, 100.0);
    let under = v.t_at(25.0);
    v.zoom(2.0, 25.0);
    assert_eq!(v.span(), 5 * S);
    assert_eq!(v.t_at(25.0), under);
    assert_eq!((v.t0(), v.t1()), (1_250 * MS, 6_250 * MS));
    // Zooming far in stops at the narrowest span; far out at the whole recording.
    v.zoom(1e12, 50.0);
    assert_eq!(v.span(), MIN_SPAN_NS);
    v.zoom(1e-12, 50.0);
    assert!(v.is_whole());
    // A zoom near the end slides the span back inside.
    v.zoom(4.0, 100.0);
    assert_eq!((v.t0(), v.t1()), (7_500 * MS, 10 * S));
    v.zoom(f64::NAN, 10.0);
    assert_eq!(v.span(), 2_500 * MS, "a bad factor changes nothing");
}

#[test]
fn the_wheel_zooms_with_dy_and_pans_with_dx_within_the_recording() {
    let mut v = View::new(10 * S, 100.0);
    assert!(v.wheel(0.0, WHEEL_POINTS as f32, 0.0));
    assert_eq!((v.t0(), v.t1()), (0, 5 * S));
    assert!(!v.wheel(50.0, 0.0, 0.0), "already at the start");
    assert!(v.wheel(-50.0, 0.0, 0.0));
    assert_eq!((v.t0(), v.t1()), (2_500 * MS, 7_500 * MS));
    v.pan(-1000.0);
    assert_eq!(v.t1(), 10 * S);
    assert!(v.wheel(0.0, -(WHEEL_POINTS as f32) * 4.0, 50.0));
    assert!(v.is_whole());
}

#[test]
fn reveal_and_show_range_bring_times_on_screen() {
    let mut v = View::new(10 * S, 100.0);
    v.zoom(10.0, 0.0);
    assert_eq!((v.t0(), v.t1()), (0, S));
    v.reveal(500 * MS);
    assert_eq!(v.t0(), 0, "already shown");
    v.reveal(3 * S);
    assert_eq!((v.t0(), v.t1()), (2 * S + 1, 3 * S + 1));
    v.reveal(S);
    assert_eq!(v.t0(), S);
    v.show_range(6 * S, 4 * S);
    assert_eq!((v.t0(), v.t1()), (4 * S - 100 * MS, 6 * S + 100 * MS));
    v.fit();
    assert!(v.is_whole());
}

#[test]
fn layout_stacks_the_shown_lanes_in_order() {
    let lanes = layout(&[Track::Video, Track::Perf], 2.0);
    let tracks: Vec<_> = lanes.iter().map(|l| l.track).collect();
    assert_eq!(
        tracks,
        [Track::Input, Track::Device, Track::App, Track::Network, Track::Logs, Track::Signposts, Track::Attachments, Track::Markers]
    );
    assert_eq!(lanes[0].y, 0.0);
    assert_eq!(lanes[1].y, height(Track::Input) + 2.0);
    assert_eq!(lane_at(&lanes, 1.0), Some((Track::Input, 1.0 / 16.0)));
    assert_eq!(lane_at(&lanes, 16.5), None, "in the gap");
    assert_eq!(lane_at(&lanes, 1e4), None);
    assert_eq!(layout(&[], 0.0).len(), Track::ALL.len());
}

#[test]
fn input_lane_has_a_dot_per_column_with_counts_and_a_bar_for_a_swipe() {
    let (v, d) = fixture();
    let g = marks(&v, &d.input);
    let dots: Vec<_> = g.iter().filter(|g| !g.bar).map(|g| (g.c0, g.count, g.tone)).collect();
    assert_eq!(dots, [(5, 2, Tone::Plain), (20, 1, Tone::Failed)]);
    let bars: Vec<_> = g.iter().filter(|g| g.bar).map(|g| (g.c0, g.c1, g.tone)).collect();
    assert_eq!(bars, [(30, 34, Tone::Plain)]);
}

#[test]
fn app_lane_shows_the_crash_over_the_launch_in_a_shared_column() {
    let (v, d) = fixture();
    let g = marks(&v, &d.app);
    assert_eq!(g, [Glyph { c0: 40, c1: 40, row: 0, tone: Tone::Crash, count: 2, bar: false }]);
    assert_eq!(marks(&v, &d.device).len(), 1);
    assert_eq!(marks(&v, &d.markers)[0].c0, 90);
}

#[test]
fn a_recording_that_grows_keeps_what_is_on_screen() {
    let mut v = View::new(0, 100.0);
    v.set_duration(10 * S);
    assert_eq!((v.is_whole(), v.t1()), (true, 10 * S), "all of it stays all of it");
    v.show_range(S, 3 * S);
    let on_screen = (v.t0(), v.t1());
    v.set_duration(20 * S);
    assert_eq!((v.t0(), v.t1(), v.duration_ns()), (on_screen.0, on_screen.1, 20 * S));
    v.set_duration(2 * S);
    assert!(v.t1() <= 2 * S && v.t0() < v.t1(), "and it stays in one that is shorter");
}

#[test]
fn a_span_that_started_before_the_view_is_still_drawn() {
    let (mut v, d) = fixture();
    v.show_range(3_300 * MS, 4_300 * MS);
    assert_eq!((v.t0(), v.t1()), (3_250 * MS, 4_350 * MS));
    let g = marks(&v, &d.input);
    assert_eq!(g.len(), 1);
    assert!(g[0].bar && g[0].c0 == 0, "{g:?}");
}

#[test]
fn signposts_pack_their_overlaps_and_name_what_is_under_the_pointer() {
    let (v, mut d) = fixture();
    let row = |t: i64, end: Option<i64>, name: &str| Signpost {
        t,
        end,
        open: name == "stuck",
        pid: 7,
        name: name.into(),
        category: "com.acme:net".into(),
    };
    let s = S as i64;
    for r in [row(s, Some(4 * s), "load"), row(2 * s, Some(3 * s), "parse"), row(6 * s, None, "stuck")] {
        d.push_signpost(&r);
    }
    d.finish();
    assert_eq!(d.signpost_rows, [0, 1, 0], "parse runs inside load");
    let g = signposts(&v, &d);
    assert_eq!(g.iter().map(|g| g.row).collect::<Vec<_>>(), [0, 0, 1]);
    let at = |t: u64, fy: f32| hit(&v, &d, Track::Signposts, v.x_of(t), fy);
    let parse = at(2_500 * MS, 0.5);
    assert_eq!(parse.target, Target::Row(Track::Signposts, 1));
    assert!(parse.text.starts_with("parse · com.acme:net") && parse.text.ends_with(" for 1.0 s"), "{}", parse.text);
    assert!(at(6 * S, 0.1).text.contains("(still open)"));
}

#[test]
fn network_lane_colors_flows_by_status_in_packed_rows() {
    let (v, d) = fixture();
    assert_eq!(d.flow_rows, [0, 1, 0, 0], "the 404 overlaps the 200 and takes the next row");
    let mut g: Vec<_> = flows(&v, &d).into_iter().map(|g| (g.row, g.c0, g.c1, g.tone)).collect();
    g.sort();
    assert_eq!(g, [(0, 10, 11, Tone::Ok), (0, 50, 52, Tone::ServerError), (0, 70, 70, Tone::Failed), (1, 11, 13, Tone::ClientError)]);
    assert_eq!(Tone::of_status(Some(302)), Tone::Redirect);
    assert_eq!(Tone::of_status(Some(101)), Tone::Plain);
}

#[test]
fn logs_lane_counts_lines_per_column_and_ticks_errors() {
    let (v, d) = fixture();
    let l = logs(&v, &d);
    assert_eq!(l.counts.len(), 100);
    assert_eq!((l.counts[10], l.counts[80], l.max), (10, 1, 10));
    assert_eq!(l.counts.iter().sum::<u32>(), 11);
    let ticks: Vec<_> = l.errors.iter().enumerate().filter(|(_, n)| **n > 0).map(|(c, n)| (c, *n)).collect();
    assert_eq!(ticks, [(10, 2)], "the warning is no error");
    assert_eq!(l.level(10), 1.0);
    assert!(l.level(80) > 0.0 && l.level(80) < 1.0);
    assert_eq!(l.level(0), 0.0);
}

#[test]
fn perf_lane_scales_each_column_to_the_values_on_screen() {
    let (v, d) = fixture();
    let s = spark(&v, &d, "frames.fps");
    assert_eq!((s.lo, s.hi), (30.0, 60.0));
    assert_eq!(s.cols[0], Some([1.0, 1.0, 1.0]));
    let mid = s.cols[20].unwrap();
    assert_eq!(mid[0], 0.0);
    assert!((mid[1] - 1.0 / 3.0).abs() < 1e-6 && mid[1] == mid[2], "{mid:?}");
    assert_eq!(s.cols.iter().flatten().count(), 4);
    assert!(spark(&v, &d, "cpu.pct").cols.iter().all(Option::is_none));
}

#[test]
fn attachments_lane_draws_each_attachment_over_its_span() {
    let (mut v, d) = fixture();
    assert_eq!(attachments(&v, &d), [Bar { c0: 20, c1: 39, index: 0 }]);
    v.zoom(10.0, 90.0);
    assert!(attachments(&v, &d).is_empty());
}

#[test]
fn hover_names_the_nearest_item_and_a_press_seeks_to_it() {
    let (v, d) = fixture();
    let h = hit(&v, &d, Track::Input, 5.1, 0.5);
    assert_eq!(h.target, Target::Row(Track::Input, 0));
    assert_eq!(h.t, 500 * MS);
    assert!(h.text.starts_with("tap x=1 · 0:00.5") && h.text.ends_with("(+1 near)"), "{}", h.text);
    let swipe = hit(&v, &d, Track::Input, 32.0, 0.5);
    assert_eq!(swipe.t, 3_200 * MS, "inside a span the time is the pointer's");
    assert!(swipe.text.contains("for 500 ms"), "{}", swipe.text);
    assert_eq!(hit(&v, &d, Track::Input, 60.0, 0.5).target, Target::Time);
    let net = hit(&v, &d, Track::Network, 12.0, 0.5);
    assert_eq!(net.target, Target::Row(Track::Network, 1), "the middle row is the 404's");
    assert!(net.text.contains("· 404"), "{}", net.text);
    let logs = hit(&v, &d, Track::Logs, 10.0, 0.5);
    assert_eq!(logs.target, Target::Logs { lines: 10, errors: 2 });
    assert!(logs.text.starts_with("10 lines, 2 errors"), "{}", logs.text);
    let perf = hit(&v, &d, Track::Perf, 20.0, 0.1);
    assert_eq!(perf.text, "frames.fps 30 · 0:02.0");
    assert!(hit(&v, &d, Track::Perf, 20.0, 0.6).text.contains("cpu.pct: no samples"));
    let att = hit(&v, &d, Track::Attachments, 25.0, 0.5);
    assert_eq!(att.target, Target::Attachment(0));
    assert!(att.text.ends_with("double-click to open"), "{}", att.text);
    assert_eq!(hit(&v, &d, Track::Video, 50.0, 0.5).text, "Frame at 0:05.0");
}

#[test]
fn a_click_seeks_and_a_drag_selects_and_the_ruler_always_scrubs() {
    let v = View::new(10 * S, 100.0);
    assert_eq!(press(&v, 10.0, 12.0, false), Press::Seek(1_200 * MS));
    assert_eq!(press(&v, 10.0, 40.0, false), Press::Select(S, 4 * S));
    assert_eq!(press(&v, 40.0, 10.0, false), Press::Select(4 * S, S));
    assert_eq!(press(&v, 10.0, 40.0, true), Press::Seek(4 * S));
}

#[test]
fn the_ruler_labels_round_steps_far_enough_apart() {
    let v = View::new(10 * S, 720.0);
    let (ticks, step) = ruler(&v);
    assert_eq!(step, S);
    assert_eq!(ticks.len(), 11);
    assert_eq!(ticks[3], (216.0, "0:03".to_owned()));
    let mut z = v;
    z.zoom(1000.0, 360.0);
    let (ticks, step) = ruler(&z);
    assert_eq!(step, MS);
    assert!(ticks.iter().all(|(_, l)| l.starts_with("0:0") && l.len() == 8), "{ticks:?}");
    assert_eq!(clock(75 * S + 250 * MS, 100 * MS), "1:15.2");
    assert_eq!(clock(1_500, 1), "0:00.000001");
}

#[test]
fn drawing_a_million_log_lines_visits_only_the_columns() {
    let mut d = Data::default();
    for i in 0..1_000_000u64 {
        d.push_log((i * 10_000) as i64, if i % 1000 == 0 { "E" } else { "D" });
    }
    d.finish();
    let v = View::new(10 * S, 1000.0);
    let l = logs(&v, &d);
    assert_eq!(l.counts.iter().sum::<u32>(), 1_000_000);
    assert!(l.counts.iter().all(|&n| n == 1000));
    assert_eq!(l.errors.iter().sum::<u32>(), 1000);
}

/// The coarse timing the PR quotes: `cargo test -p simee-core --release -- --ignored
/// lanes_draw_cost --nocapture`.
#[test]
#[ignore]
fn lanes_draw_cost() {
    for n in [10_000u64, 1_000_000] {
        let mut d = Data::default();
        for i in 0..n {
            d.push_log((i * (10 * S / n)) as i64, if i % 1000 == 0 { "E" } else { "D" });
        }
        d.finish();
        let v = View::new(10 * S, 1600.0);
        let runs = 200;
        let start = std::time::Instant::now();
        for _ in 0..runs {
            std::hint::black_box(logs(&v, &d));
        }
        println!("{n} lines, 1600 columns: {:?} per draw", start.elapsed() / runs);
    }
}

#[test]
fn the_device_lane_has_a_bar_for_each_movement_of_the_hinge_and_a_dot_for_each_other_change() {
    use crate::recording::device_state::{DeviceStates, tests::DUO};
    let states = |text: &str| {
        let mut d = Data::default();
        d.push_device_states(&DeviceStates::parse(text.as_bytes()));
        d.finish();
        d.device.items.iter().map(|i| (i.t / MS, i.end / MS, i.text.clone())).collect::<Vec<_>>()
    };
    let row = |t, end, text: &str| (t, end, text.to_owned());
    assert_eq!(
        states(DUO),
        [
            row(1000, 3000, "hinge 0° → 180°, open"),
            row(1947, 1947, "inner screen shows"),
            row(4000, 6000, "hinge 180° → 0°, closed"),
            row(5063, 5063, "outer screen shows"),
        ]
    );
    // A phone, and a track that ends as the hinge moves.
    let phone = r#"{"t":0,"rotation":0,"screen":"on"}
{"t":1000000,"rotation":90,"screen":"on"}
{"t":2000000,"rotation":90,"screen":"off"}"#;
    assert_eq!(states(phone), [row(1, 1, "rotation 90°"), row(2, 2, "screen off")]);
    let cut = r#"{"t":0,"angle":0.0,"moving":true}
{"t":1000000,"angle":40.0,"moving":true}
{"t":2000000,"angle":50.0,"moving":true}"#;
    assert_eq!(states(cut), [row(0, 2, "hinge 0° → 50°")]);
    let folded_at_once = r#"{"t":0,"angle":180.0,"posture":"open"}
{"t":1000000,"angle":0.0,"posture":"closed"}"#;
    assert_eq!(states(folded_at_once), [row(1, 1, "hinge 180° → 0°, closed")]);
    let gap = r#"{"t":0,"angle":0.0,"moving":true}
{"t":1000000,"angle":40.0,"moving":true}
{"t":2000000,"unknown":true}
{"t":5000000,"angle":40.0}
{"t":6000000,"unknown":true}"#;
    assert_eq!(states(gap), [row(0, 1, "hinge 0° → 40°"), row(2, 5, "device state unknown"), row(6, 6, "device state unknown")]);
    assert_eq!(states(r#"{"t":3000000,"unknown":true}"#), [row(3, 3, "device state unknown")], "never read at all");
    assert_eq!(states(r#"{"t":3000000,"angle":0.0}"#), []);
    assert_eq!(states(""), []);
}

/// A small generator of numbers below `n`, the same each run.
fn numbers() -> impl FnMut(u64) -> u64 {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    move |n| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    }
}

/// Spans are counted by where they begin and end; walking each one's columns gives the same bars.
#[test]
fn bars_are_what_walking_every_column_of_every_span_gives() {
    let mut below = numbers();
    for round in 0..40 {
        let mut d = Data::default();
        for _ in 0..below(120) {
            let (t, len) = (below(10 * S), below(4) * below(3 * S));
            let status = [Some(200), Some(302), Some(404), Some(503), None, Some(100)][below(6) as usize];
            d.push_flow(&flow(t, t + len, status));
            d.push_event(&event(t, Some(len), "app", if below(3) == 0 { "crash" } else { "x" }, Some(below(4) > 0)));
        }
        d.finish();
        let mut v = View::new(10 * S, 1.0 + below(300) as f32);
        v.zoom([1.0, 3.0, 1e4][round % 3], below(300) as f32);

        let mut cells = vec![vec![None; v.columns()]; FLOW_ROWS];
        for (f, row) in d.flows.items.iter().zip(&d.flow_rows).filter(|(f, _)| f.t < v.t1 && f.end >= v.t0) {
            if f.end == v.t0 && f.end > f.t {
                continue;
            }
            let last = if f.end > f.t { f.end - 1 } else { f.t };
            cells[usize::from(*row)][v.clamp_column(f.t)..=v.clamp_column(last)].iter_mut().for_each(|c| worst(c, f.tone));
        }
        let mut want = Vec::new();
        cells.iter().enumerate().for_each(|(row, cells)| runs(cells, row as u8, true, true, &mut want));
        assert_eq!(flows(&v, &d), want, "{v:?}");

        let mut bars = vec![None; v.columns()];
        for i in d.app.items.iter().filter(|i| i.end > i.t && i.t < v.t1 && i.end > v.t0) {
            bars[v.clamp_column(i.t)..=v.clamp_column(i.end - 1)].iter_mut().for_each(|c| worst(c, i.tone));
        }
        let mut want = Vec::new();
        runs(&bars, 0, true, true, &mut want);
        let got: Vec<_> = marks(&v, &d.app).into_iter().filter(|g| g.bar).collect();
        assert_eq!(got, want, "{v:?}");
    }
}

#[test]
fn every_tone_is_at_its_own_number() {
    assert!(Tone::ALL.iter().enumerate().all(|(i, t)| *t as usize == i));
    assert!(Tone::ALL.is_sorted());
}

/// The quick division of [`View::column_of`] is the exact one, on spans too long for it as well.
#[test]
fn a_columns_number_is_exact_for_any_span() {
    let mut below = numbers();
    for duration in [1, 7, 1_000, 10 * S, u64::MAX / 3, u64::MAX] {
        let v = View::new(duration, 1.0 + below(4_000) as f32);
        for _ in 0..200 {
            let t = below(duration);
            let want = u128::from(t) * v.columns() as u128 / u128::from(duration);
            assert_eq!(v.column_of(t), Some(want as usize), "{t} of {duration}");
        }
        assert_eq!(v.column_of(duration), None);
    }
}

#[test]
fn a_width_is_whole_and_bounded() {
    let mut v = View::new(10 * S, 100.6);
    assert_eq!((v.width(), v.columns(), v.x_of(10 * S)), (100.0, 100, 100.0));
    for (width, want) in [(f32::INFINITY, MAX_WIDTH), (1e9, MAX_WIDTH), (0.0, 1.0), (-5.0, 1.0), (f32::NAN, 1.0), (7.9, 7.0)] {
        v.set_width(width);
        assert_eq!((v.width(), v), (want, View::new(10 * S, width)), "{width}");
    }
}

#[test]
fn a_recording_without_signposts_has_no_lane_for_them() {
    let (_, mut d) = fixture();
    let tracks = |d: &Data, hidden: &[Track]| layout_of(d, hidden, 2.0).iter().map(|l| l.track).collect::<Vec<_>>();
    assert_eq!(layout_of(&d, &[], 2.0), layout(&[Track::Signposts], 2.0));
    d.push_signpost(&Signpost { t: 0, end: None, open: false, pid: 1, name: "a".into(), category: "b".into() });
    d.finish();
    assert_eq!(tracks(&d, &[]), Track::ALL);
    assert!(!tracks(&d, &[Track::Signposts]).contains(&Track::Signposts), "hidden ones stay hidden");
}

/// The pointer finds the attachments that are drawn and no others.
#[test]
fn attachments_that_share_a_column_are_one_bar_and_one_hit() {
    let mut d = Data::default();
    // The second and third are over the same columns until the view is narrower.
    let ends = [(S, 8 * S), (S, 3 * S), (S + 1, 3 * S - 1), (5 * S, 6 * S)];
    for (i, (t0_ns, t1_ns)) in ends.into_iter().enumerate() {
        d.push_attachment(&Attachment { name: format!("a{i}"), kind: "x".into(), t0_ns, t1_ns, ..Default::default() });
    }
    d.finish();
    let v = View::new(10 * S, 100.0);
    let drawn = |v: &View| attachments(v, &d).iter().map(|b| b.index).collect::<Vec<_>>();
    assert_eq!(drawn(&v), [0, 2, 3]);
    let at = |v: &View, t| hit(v, &d, Track::Attachments, v.x_of(t), 0.5).target;
    assert_eq!((at(&v, 2 * S), at(&v, 5 * S + S / 2)), (Target::Attachment(2), Target::Attachment(3)));
    assert_eq!((at(&v, 4 * S), at(&v, 9 * S)), (Target::Attachment(0), Target::Time));
    // Two that began before the view have a bar each while they end apart.
    let mut near = v;
    near.show_range(2 * S, 4 * S);
    assert_eq!(drawn(&near), [0, 2]);
    let mut nearest = v;
    (nearest.t0, nearest.t1) = (3 * S - 10, 3 * S + 10);
    assert_eq!(drawn(&nearest), [0, 1, 2], "zoomed in, each is there");

    // However many there are.
    for i in 0..50_000 {
        let t0_ns = i * 7_919 % 10_000 * 1_000_000;
        d.push_attachment(&Attachment { t0_ns, t1_ns: t0_ns + i * 104_729 % 5_000 * 1_000_000, ..Default::default() });
    }
    d.finish();
    for v in [v, near] {
        let bars = attachments(&v, &d);
        assert_eq!(bars.len(), MAX_BARS * v.columns());
        assert!(bars.is_sorted_by_key(|b| b.index), "painted by start time");
        for x in 0..100u8 {
            if let Target::Attachment(i) = hit(&v, &d, Track::Attachments, x.into(), 0.5).target {
                assert!(bars.iter().any(|b| b.index == i));
            }
        }
    }
}
