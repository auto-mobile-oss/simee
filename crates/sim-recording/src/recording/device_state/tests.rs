#![allow(clippy::unwrap_used)]

use super::*;
use crate::recording::events::encode;

/// `testdata/recordings/v1/fold-duo/device_state.jsonl` of the fold fixtures (#6295), as it is there.
pub(crate) const DUO: &str = r#"{"t":0,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":1000000000,"angle":0.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":1063333333,"angle":5.7,"display":"outer","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"closed+toOpen"}
{"t":1947777777,"angle":85.3,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"partiallyOpen+toOpen"}
{"t":3000000000,"angle":180.0,"display":"inner","posture":"open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"openFlat"}
{"t":4000000000,"angle":180.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"openFlat"}
{"t":4148888888,"angle":166.6,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"partiallyOpen+toClosed"}
{"t":5063333333,"angle":84.3,"display":"outer","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"closed+toClosed"}
{"t":5975555555,"angle":2.2,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":6000000000,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
"#;

/// Rows of `fold-pixel`: the hinge starts to move, the screens swap, it rests and starts back.
const PIXEL: &str = r#"{"t":0,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1000000000,"angle":0.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1100000000,"angle":9.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1200000000,"angle":18.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1300000000,"angle":27.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1400000000,"angle":36.0,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1500000000,"angle":45.0,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":1600000000,"angle":54.0,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":2600000000,"angle":144.0,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":2700000000,"angle":153.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":2800000000,"angle":162.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":2900000000,"angle":171.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":3000000000,"angle":180.0,"display":"inner","posture":"open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
{"t":4000000000,"angle":180.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
"#;

const MS: i64 = 1_000_000;

fn state(angle: f64, moving: bool) -> State {
    State { angle: Some(angle), moving, ..State::default() }
}

fn row(ms: i64, angle: f64, moving: bool) -> Row {
    Row { t: ms * MS, state: state(angle, moving) }
}

/// The rows made of `readings` `(ms, angle, moving)`, as (ms, angle, moving).
fn made(readings: &[(i64, f64, bool)]) -> Vec<(i64, f64, bool)> {
    let mut c = Coalescer::default();
    for (ms, angle, moving) in readings {
        c.push(ms * MS, state(*angle, *moving));
    }
    short(&c.finish(i64::MAX))
}

fn short(rows: &[Row]) -> Vec<(i64, f64, bool)> {
    rows.iter().map(|r| (r.t / MS, r.state.angle.unwrap(), r.state.moving)).collect()
}

fn text(rows: &[Row]) -> String {
    rows.iter().map(|r| String::from_utf8(encode(r).unwrap()).unwrap() + "\n").collect()
}

#[test]
fn a_fixtures_rows_go_through_the_reader_and_the_writer_unchanged() {
    for (fixture, rows) in [(DUO, 10), (PIXEL, 14)] {
        let states = DeviceStates::parse(fixture.as_bytes());
        assert_eq!(states.rows().len(), rows);
        assert!(states.rows()[2].state.src.angle.is_some());
        let mut c = Coalescer::default();
        for r in states.rows() {
            c.push(r.t, r.state.clone());
            // The same reading again says nothing new.
            c.push(r.t + 1, r.state.clone());
        }
        assert_eq!(text(&c.finish(i64::MAX)), fixture);
    }
}

#[test]
fn what_the_device_does_not_say_is_absent_and_a_newer_simees_words_dont_lose_the_row() {
    let phone = Row { t: 5, state: State { rotation: Some(90), screen: Some(Screen::Locked), ..State::default() } };
    assert_eq!(text(std::slice::from_ref(&phone)), "{\"t\":5,\"rotation\":90,\"screen\":\"locked\"}\n");
    let newer = r#"{"t":5,"display":"third","posture":"rolled","screen":"dimmed","angle":10.0,"warmth":{"c":3}}"#;
    let states = DeviceStates::parse(newer.as_bytes());
    let s = &states.rows()[0].state;
    assert_eq!((s.display, s.posture, s.screen), (Some(Display::Unknown), Some(Posture::Unknown), Some(Screen::Unknown)));
    assert_eq!(s.angle, Some(10.0));
}

#[test]
fn a_track_cut_off_in_a_row_reads_up_to_it() {
    let whole = DeviceStates::parse(DUO.as_bytes());
    let last = DUO.trim_end().rfind('\n').unwrap();
    for cut in last + 1..DUO.len() - 2 {
        assert_eq!(DeviceStates::parse(&DUO.as_bytes()[..cut]).rows(), &whole.rows()[..9], "cut at {cut}");
    }
    assert!(DeviceStates::parse(b"").at(0).is_none());
}

#[test]
fn the_angle_is_on_the_line_while_the_hinge_moves_and_held_while_it_rests() {
    let states = DeviceStates::parse(DUO.as_bytes());
    let angle = |ms: i64| states.at(ms * MS).unwrap().state.angle.unwrap();
    assert_eq!((angle(0), angle(999), angle(1000)), (0.0, 0.0, 0.0));
    assert!((angle(1500) - 45.0).abs() < 0.1, "{}", angle(1500));
    assert!((angle(2500) - 135.0).abs() < 0.2, "{}", angle(2500));
    assert_eq!((angle(3000), angle(3500), angle(9000)), (180.0, 180.0, 0.0));
    // Only the angle is drawn: everything else is the row's.
    let mid = states.at(1500 * MS).unwrap();
    assert_eq!((mid.t, mid.state.display, mid.state.state.as_deref()), (1_063_333_333, Some(Display::Outer), Some("closed+toOpen")));
    // Before the first row: that row, with its own later time.
    let late = DeviceStates::new(vec![row(40, 0.0, true), row(80, 90.0, false)]);
    assert_eq!(late.at(0), Some(row(40, 0.0, true)));
    // The angle goes missing, or the track ends, as it moves.
    let lost = DeviceStates::new(vec![row(0, 10.0, true), Row { t: 10 * MS, state: State::default() }]);
    assert_eq!(lost.at(5 * MS).unwrap().state.angle, Some(10.0));
    assert_eq!(DeviceStates::new(vec![row(0, 10.0, true)]).at(5 * MS).unwrap().state.angle, Some(10.0));
    // Times no recording has.
    let far = DeviceStates::new(vec![Row { t: i64::MIN, state: state(0.0, true) }, Row { t: i64::MAX, state: state(100.0, false) }]);
    assert!((far.at(0).unwrap().state.angle.unwrap() - 50.0).abs() < 0.001);
}

#[test]
fn a_fast_source_makes_ten_rows_a_second_and_the_drawn_angle_stays_on_its_ramp() {
    // Half an hour of a hinge that never rests, read 60 times a second.
    let angle = |t: i64| {
        let phase = (t / MS % 4000) as f64 / 2000.0;
        180.0 * if phase < 1.0 { phase } else { 2.0 - phase }
    };
    let mut c = Coalescer::default();
    let mut rows = Vec::new();
    let end = 1800 * 1000 * MS;
    let mut t = 0;
    while t < end {
        c.push(t, state(angle(t), true));
        t += 16_666_667;
        if t % (1000 * MS) < 16_666_667 {
            rows.extend(c.settled(t));
        }
    }
    rows.extend(c.finish(i64::MAX));
    assert!((17_000..=18_001).contains(&rows.len()), "{}", rows.len());
    let states = DeviceStates::new(rows);
    for i in 0..5000 {
        let t = i * 357_913_941 % (end - 200 * MS);
        let drawn = states.at(t).unwrap().state.angle.unwrap();
        assert!((drawn - angle(t)).abs() < 10.0, "{drawn} at {t}, not {}", angle(t));
    }
}

#[test]
fn a_poll_a_moment_early_or_late_keeps_its_pace() {
    let readings: Vec<_> = (0..100i64).map(|i| (i * 100 + [0, 3, -2, 1][i as usize % 4], i as f64, true)).collect();
    let n = made(&readings).len();
    assert!(n >= 95, "{n} of 100");
}

#[test]
fn a_change_of_anything_but_the_angle_makes_a_row_at_once() {
    let mut c = Coalescer::default();
    let on = |display, moving| State { display: Some(display), ..state(20.0, moving) };
    c.push(0, on(Display::Outer, true));
    c.push(MS, on(Display::Inner, true));
    c.push(2 * MS, on(Display::Inner, false));
    c.push(3 * MS, on(Display::Inner, false));
    assert_eq!(c.finish(i64::MAX).iter().map(|r| r.t / MS).collect::<Vec<_>>(), [0, 1, 2]);
}

#[test]
fn a_hinge_that_stalls_is_held_until_it_goes_on() {
    let rows = made(&[(0, 0.0, true), (100, 40.0, true), (200, 40.0, true), (900, 40.0, true), (1000, 50.0, true), (1100, 60.0, false)]);
    assert_eq!(rows, [(0, 0.0, true), (100, 40.0, true), (900, 40.0, true), (1000, 50.0, true), (1100, 60.0, false)]);
}

#[test]
fn late_readings_are_put_in_order_and_those_too_late_are_counted() {
    let mut c = Coalescer::default();
    c.push(0, state(0.0, false));
    c.push(1300 * MS, state(30.0, true));
    c.push(1100 * MS, state(10.0, true));
    assert_eq!(short(&c.settled(1700 * MS)), [(0, 0.0, false), (1100, 10.0, true)], "1300 ms isn't settled yet");
    c.push(1200 * MS, state(20.0, true));
    c.push(1000 * MS, state(5.0, true));
    assert_eq!(short(&c.finish(i64::MAX)), [(1200, 20.0, true), (1300, 30.0, true)]);
    assert_eq!((c.late(0, 5000 * MS), c.late(1001 * MS, 5000 * MS)), (1, 0));
    c.forget_late(1001 * MS);
    assert_eq!(c.late(0, 5000 * MS), 0);
}

#[test]
fn a_gap_is_unknown_until_the_next_reading() {
    let mut c = Coalescer::default();
    c.push(0, state(0.0, true));
    c.push(100 * MS, state(40.0, true));
    c.push(150 * MS, state(45.0, true));
    c.gap(200 * MS);
    c.gap(300 * MS);
    c.push(2000 * MS, state(170.0, true));
    c.push(2100 * MS, state(180.0, false));
    let rows = c.finish(i64::MAX);
    assert_eq!(rows.iter().map(|r| r.t / MS).collect::<Vec<_>>(), [0, 100, 150, 200, 2000, 2100]);
    let states = DeviceStates::parse(text(&rows).as_bytes());
    assert_eq!(states.at(180 * MS).unwrap().state, state(45.0, true), "the hinge is held up to it");
    let gone = Row { t: 200 * MS, state: State { unknown: true, ..State::default() } };
    assert_eq!(states.at(1000 * MS), Some(gone.clone()));
    assert_eq!(text(&[gone]), "{\"t\":200000000,\"unknown\":true}\n");
    // At rest too.
    let mut c = Coalescer::default();
    c.push(0, state(10.0, false));
    c.gap(100 * MS);
    c.push(900 * MS, state(10.0, false));
    let states = DeviceStates::new(c.finish(i64::MAX));
    let unknown: Vec<_> = [50, 100, 899, 900].iter().map(|t| states.at(t * MS).unwrap().state.unknown).collect();
    assert_eq!(unknown, [false, true, true, false]);
}

#[test]
fn a_source_that_says_only_changes_loses_none_before_a_pause() {
    let rows = made(&[(0, 10.0, true), (50, 60.0, true), (2000, 70.0, true)]);
    assert_eq!(rows, [(0, 10.0, true), (50, 60.0, true), (2000, 70.0, true)]);
    // Back to the angle written last.
    let rows = made(&[(0, 10.0, true), (50, 60.0, true), (2000, 10.0, true)]);
    assert_eq!(rows, [(0, 10.0, true), (50, 60.0, true), (2000, 10.0, true)]);
    // And to one at rest.
    let rows = made(&[(0, 10.0, true), (50, 60.0, true), (2000, 70.0, false)]);
    assert_eq!(rows, [(0, 10.0, true), (50, 60.0, true), (2000, 70.0, false)]);
    // It doesn't wait for the next reading either.
    let mut c = Coalescer::default();
    c.push(0, state(10.0, true));
    c.push(50 * MS, state(60.0, true));
    assert_eq!(short(&c.settled(2000 * MS)), [(0, 10.0, true), (50, 60.0, true)]);
    // A stall's end is kept too, however often the rows are asked for.
    let mut c = Coalescer::default();
    c.push(0, state(10.0, true));
    c.push(1000 * MS, state(10.0, true));
    assert_eq!(short(&c.settled(2000 * MS)), [(0, 10.0, true)]);
    c.push(2000 * MS, state(70.0, false));
    assert_eq!(short(&c.finish(i64::MAX)), [(1000, 10.0, true), (2000, 70.0, false)]);
    // Still ten a second, whatever the pauses.
    let mut readings = Vec::new();
    for i in 0..400 {
        readings.push((i * 150, (i % 300) as f64, true));
        readings.push((i * 150 + 40, (i % 300) as f64 + 0.5, true));
    }
    let n = made(&readings).len();
    assert!(n <= 602, "{n} in a minute");
}

#[test]
fn an_angle_stays_in_the_hinges_range() {
    assert_eq!(made(&[(0, -3.0, false), (100, 1000.0, false)]), [(0, 0.0, false), (100, 360.0, false)]);
    let mut c = Coalescer::default();
    c.set_range(0.0, 180.0);
    c.set_range(200.0, f64::NAN);
    c.set_range(200.0, 100.0);
    c.push(0, state(181.5, false));
    assert_eq!(short(&c.finish(i64::MAX)), [(0, 180.0, false)]);
}

#[test]
fn readings_from_after_the_end_are_dropped() {
    let mut c = Coalescer::default();
    c.push(0, state(0.0, false));
    c.push(100 * MS, state(10.0, false));
    c.push(101 * MS, state(20.0, false));
    assert_eq!(short(&c.finish(100 * MS)), [(0, 0.0, false), (100, 10.0, false)]);
    assert!(c.finish(i64::MAX).is_empty());
}

#[test]
fn the_last_reading_is_always_written() {
    assert_eq!(made(&[(0, 0.0, true), (10, 9.0, true)]), [(0, 0.0, true), (10, 9.0, true)]);
}

#[test]
fn the_state_from_before_the_start_is_the_state_at_the_start() {
    assert_eq!(made(&[(-900, 0.0, false), (-100, 90.0, false), (300, 120.0, false)]), [(0, 90.0, false), (300, 120.0, false)]);
}

#[test]
fn angles_are_written_to_a_tenth_of_a_degree() {
    // What an `f32` of 5.7 is.
    assert_eq!(made(&[(0, f64::from(5.7f32), false)]), [(0, 5.7, false)]);
    let mut c = Coalescer::default();
    c.push(0, state(-0.01, false));
    assert_eq!(text(&c.finish(i64::MAX)), "{\"t\":0,\"angle\":0.0}\n");
    c = Coalescer::default();
    c.push(0, state(f64::NAN, false));
    assert_eq!(text(&c.finish(i64::MAX)), "{\"t\":0}\n");
}

#[test]
fn a_cut_starts_with_the_state_in_force() {
    let states = DeviceStates::new(vec![row(0, 0.0, false), row(1000, 0.0, true), row(2000, 100.0, false), row(5000, 0.0, false)]);
    assert_eq!(states.cut(1500 * MS, 4000 * MS), [row(0, 50.0, true), row(500, 100.0, false)]);
    assert_eq!(states.cut(1333 * MS, 1400 * MS), [row(0, 33.3, true)], "written to a tenth, as every row");
    assert_eq!(states.cut(9000 * MS, 9500 * MS), [row(0, 0.0, false)], "a quiet device still says how it is");
    let late = DeviceStates::new(vec![row(700, 5.0, false)]);
    assert_eq!(late.cut(100 * MS, 900 * MS), [row(600, 5.0, false)]);
}
