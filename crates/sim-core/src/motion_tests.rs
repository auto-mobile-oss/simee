#![allow(clippy::unwrap_used)]

use super::*;

const W: usize = 24;
const H: usize = 1680;
const PT: f64 = 840.0;

/// A page of uneven text, drawn from row `y` of an endless one.
fn ink(y: i64, x: usize) -> u8 {
    let line = y.div_euclid(44);
    let in_text = y.rem_euclid(44) < 18;
    let word = (line.wrapping_mul(2_654_435_761) >> (x / 2 % 13)) & 3;
    if in_text && word != 0 { 40 + (word as u8) * 30 } else { 250 }
}

/// A frame whose page went `content` points up, with a keyboard over its lowest `keys` points.
fn frame(t_ms: i64, content: f64, keys: f64) -> Picture {
    let px = H as f64 / PT;
    let (off, edge) = ((content * px).round() as i64, H - (keys * px).round() as usize);
    let rgba: Vec<u8> = (0..H)
        .flat_map(|y| (0..W).map(move |x| if y >= edge { ink((y - edge) as i64 + 90_000, W - x) / 2 } else { ink(y as i64 + off, x) }))
        .flat_map(|v| [0, v, 0, 255])
        .collect();
    Picture::of_rgba(t_ms, &rgba, W, H, 1).unwrap()
}

/// A run at 60 frames a second in which the page is at `content(ms)` and the keyboard `keys(ms)` high.
fn run(steps: Vec<Step>, ms: i64, late: i64, content: impl Fn(f64) -> f64, keys: impl Fn(f64) -> f64) -> Run {
    let pictures = (0..ms * 60 / 1000).map(|i| i * 1000 / 60).map(|t| frame(t + late, content(t as f64), keys(t as f64))).collect();
    let steps = steps.into_iter().map(|s| Step {
        t_ms: s.t_ms + late,
        until_ms: s.until_ms + late,
        path: s.path.iter().map(|(t, y)| (t + late, *y)).collect(),
        ..s
    });
    Run { pictures, steps: steps.collect(), height_pt: PT }
}

/// A finger that goes 300 pt up from 100 to 500 ms.
fn swipe() -> Step {
    let path = (0..=25).map(|i| (100 + i * 16, 0.7 - 300.0 / PT * i as f64 / 25.0)).collect();
    Step { what: "swipe".into(), t_ms: 100, until_ms: 500, path }
}

/// Where a list is that follows that finger and then rolls 120 pt on.
fn follows(t: f64) -> f64 {
    let finger = ((t - 100.0) / 400.0).clamp(0.0, 1.0) * 300.0;
    finger + 120.0 * (1.0 - (-(t - 500.0).max(0.0) / 200.0).exp())
}

#[test]
fn a_drag_is_read_off_the_frames() {
    let r = run(vec![swipe()], 2000, 0, follows, |_| 0.0);
    let c = compare(&r, &r, Tolerance::default()).unwrap();
    let d = c[0].before.unwrap();
    assert!(c[0].divergence.is_none() && c[0].before == c[0].after);
    assert!((d.moved_pt + 420.0).abs() < 4.0 && (d.at_lift_pt + 300.0).abs() < 15.0, "{d:?}");
    assert!(d.off_finger_pt < 16.0 && d.first_moved_ms.unwrap() < 40 && (400..1200).contains(&d.settled_ms), "{d:?}");
}

#[test]
fn a_run_that_started_later_or_ran_a_little_late_is_the_same() {
    let a = run(vec![swipe()], 2000, 0, follows, |_| 0.0);
    let b = run(vec![swipe()], 2000, 7_003, |t| follows(t - 20.0), |_| 0.0);
    assert_eq!(compare(&a, &b, Tolerance::default()).unwrap()[0].divergence, None);
}

#[test]
fn a_list_that_lags_or_stays_is_found() {
    let good = run(vec![swipe()], 2000, 0, follows, |_| 0.0);
    // Ends in the same place, which a look at the screen after the step calls right.
    let lags = run(vec![swipe()], 2000, 0, |t| follows(t - 180.0), |_| 0.0);
    let c = compare(&good, &lags, Tolerance::default()).unwrap();
    let d = c[0].divergence.as_ref().unwrap();
    assert!(d.from_ms < 200 && d.before_pt < d.after_pt - 50.0 && !d.before.is_empty(), "{d:?}");
    assert!(c[0].after.unwrap().first_moved_ms.unwrap() > c[0].before.unwrap().first_moved_ms.unwrap() + 120);
    let stays = run(vec![swipe()], 2000, 0, |_| 0.0, |_| 0.0);
    let c = compare(&good, &stays, Tolerance::default()).unwrap();
    assert!(c[0].divergence.is_some() && c[0].after.unwrap().first_moved_ms.is_none());
}

#[test]
fn content_that_jumps_where_it_followed_the_keyboard_is_found() {
    let tap = Step { what: "tap".into(), t_ms: 100, until_ms: 150, path: vec![(100, 0.2)] };
    let rises = |t: f64| 300.0 * (1.0 - (1.0 - ((t - 200.0) / 250.0).clamp(0.0, 1.0)).powi(2));
    let follows = run(vec![tap.clone()], 1500, 0, rises, rises);
    let jumps = run(vec![tap.clone()], 1500, 0, |t| if t >= 200.0 { 300.0 } else { 0.0 }, rises);
    assert_eq!(compare(&follows, &follows, Tolerance::default()).unwrap()[0].divergence, None);
    let c = compare(&follows, &jumps, Tolerance::default()).unwrap();
    let d = c[0].divergence.as_ref().unwrap();
    assert!(d.from_ms < 60 && d.bottom_pt < 560.0 && d.after_pt < d.before_pt - 50.0, "{d:?}");
    assert!(c[0].before.is_none(), "a tap is no drag");
}

/// `r` as a busy host records it: a frame in three.
fn sparse(r: &Run, first: usize) -> Run {
    Run { pictures: r.pictures.iter().skip(first).step_by(3).cloned().collect(), ..r.clone() }
}

#[test]
fn a_keyboard_that_comes_later_is_told_and_not_a_difference() {
    let tap = Step { what: "tap".into(), t_ms: 100, until_ms: 150, path: vec![(100, 0.2)] };
    let rises = |at: f64| move |t: f64| 300.0 * (1.0 - (1.0 - ((t - at) / 250.0).clamp(0.0, 1.0)).powi(2));
    let soon = run(vec![tap.clone()], 1500, 0, rises(200.0), rises(200.0));
    let late = run(vec![tap.clone()], 1500, 0, rises(640.0), rises(640.0));
    let c = compare(&soon, &late, Tolerance::default()).unwrap();
    assert_eq!(c[0].divergence, None);
    assert!((80..140).contains(&c[0].before_began_ms.unwrap()) && (520..580).contains(&c[0].after_began_ms.unwrap()), "{c:?}");
    // At 20 frames a second the keyboard is a third of the way up in the first frame that shows it.
    for first in 0..3 {
        assert_eq!(compare(&sparse(&soon, 0), &sparse(&late, first), Tolerance::default()).unwrap()[0].divergence, None, "{first}");
    }
}

#[test]
fn few_frames_a_second_don_t_make_a_difference_nor_hide_one() {
    let good = run(vec![swipe()], 2000, 0, follows, |_| 0.0);
    let lags = run(vec![swipe()], 2000, 0, |t| follows(t - 200.0), |_| 0.0);
    for first in 0..3 {
        assert_eq!(compare(&sparse(&good, 0), &sparse(&good, first), Tolerance::default()).unwrap()[0].divergence, None, "{first}");
        assert!(compare(&sparse(&good, 0), &sparse(&lags, first), Tolerance::default()).unwrap()[0].divergence.is_some(), "{first}");
    }
}

#[test]
fn recordings_of_other_steps_are_refused() {
    let a = run(vec![swipe()], 300, 0, |_| 0.0, |_| 0.0);
    let b = Run { steps: vec![], ..a.clone() };
    assert!(compare(&a, &b, Tolerance::default()).unwrap_err().contains("1 gestures and 0"));
    assert!(compare(&b, &a, Tolerance::default()).unwrap_err().contains("no gestures"));
    let small = Run { height_pt: 700.0, ..a.clone() };
    assert!(compare(&a, &small, Tolerance::default()).unwrap_err().contains("heights"));
}

#[test]
fn a_plane_smaller_than_it_says_is_no_picture() {
    assert!(Picture::of_rgba(0, &[0; 700], 96, 2, 1).is_none());
    assert!(Picture::of_rgba(0, &[0; 768], 96, 2, 1).is_some());
    assert!(Picture::of_rgba(0, &[0; 768], 96, 2, 8).is_none() && Picture::of_rgba(0, &[0; 768], 96, 2, 0).is_none());
    assert!(Picture::of_rgba(0, &[], usize::MAX, usize::MAX, 1).is_none());
}
