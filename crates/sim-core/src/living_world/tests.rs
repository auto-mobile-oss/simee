#![allow(clippy::unwrap_used)]

use super::*;

const HOUR: u64 = 3_600_000;

fn win(start_ms: u64, hours: u64) -> Window {
    Window { start_ms, end_ms: start_ms + hours * HOUR }
}

fn count(events: &[Event], kind: Kind) -> usize {
    events.iter().filter(|e| e.action.kind() == kind).count()
}

fn within(got: usize, want: f64, tolerance: f64) -> bool {
    (got as f64 - want).abs() <= want * tolerance
}

#[test]
fn the_same_seed_gives_the_same_events() {
    for p in [Profile::standard(), Profile::quiet(), Profile::edge()] {
        let a = generate(7, &p, win(5_000, 1)).unwrap();
        let b = generate(7, &p, win(5_000, 1)).unwrap();
        assert!(!a.is_empty(), "{}", p.name);
        assert_eq!(a, b, "{}", p.name);
    }
}

#[test]
fn another_seed_gives_other_events() {
    let p = Profile::standard();
    assert_ne!(generate(1, &p, win(0, 1)).unwrap(), generate(2, &p, win(0, 1)).unwrap());
}

#[test]
fn standard_events_are_sorted() {
    let e = generate(3, &Profile::standard(), win(0, 2)).unwrap();
    assert!(e.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));
}

#[test]
fn rates_follow_the_profile_over_a_long_run() {
    let mut p = Profile::standard();
    p.notifications_per_min = 3.0;
    p.burst_max = 3; // mean burst 2
    p.sms_per_min = 1.0;
    p.app_opens_per_min = 2.0;
    p.battery_pct_per_min = 0.0;
    p.route_step_secs = 10;
    let hours = 20;
    let minutes = (hours * 60) as f64;
    let e = generate(42, &p, win(0, hours)).unwrap();
    assert!(within(count(&e, Kind::Notification), 3.0 * 2.0 * minutes, 0.05), "{}", count(&e, Kind::Notification));
    assert!(within(count(&e, Kind::Sms), minutes, 0.08));
    assert!(within(count(&e, Kind::AppOpen), 2.0 * minutes, 0.05));
    assert_eq!(count(&e, Kind::Location), (hours * 360) as usize);
    assert_eq!(count(&e, Kind::Battery), 0);
}

#[test]
fn the_battery_drains_one_point_at_a_time_at_its_rate() {
    let mut p = Profile::standard();
    p.battery_pct_per_min = 0.5;
    let e = generate(9, &p, win(0, 1)).unwrap();
    let levels: Vec<u8> = e
        .iter()
        .filter_map(|e| match e.action {
            Action::Battery { level } => Some(level),
            _ => None,
        })
        .collect();
    assert!(within(levels.len(), 30.0, 0.15), "{}", levels.len());
    assert!(levels.windows(2).all(|w| w[1] + 1 == w[0]));
    assert!(levels.iter().all(|&l| l >= 1));
}

#[test]
fn quiet_has_fewer_events_than_standard() {
    let q = generate(5, &Profile::quiet(), win(0, 4)).unwrap();
    let s = generate(5, &Profile::standard(), win(0, 4)).unwrap();
    assert!(q.len() * 5 < s.len());
    assert_eq!(count(&q, Kind::Location), 0);
}

#[test]
fn no_event_falls_outside_the_window() {
    for p in [Profile::standard(), Profile::quiet(), Profile::edge()] {
        for (seed, w) in [(1, win(0, 1)), (2, Window { start_ms: 123_456, end_ms: 123_456 + 90_000 })] {
            for e in generate(seed, &p, w).unwrap() {
                assert!(e.at_ms >= w.start_ms && e.at_ms < w.end_ms, "{}: {e:?} in {w:?}", p.name);
            }
        }
    }
    let empty = Window { start_ms: 10, end_ms: 10 };
    assert!(generate(1, &Profile::edge(), empty).unwrap().is_empty());
}

#[test]
fn edge_has_duplicates_and_out_of_order_events() {
    let e = generate(11, &Profile::edge(), win(0, 1)).unwrap();
    assert!(e.windows(2).any(|w| w[0].at_ms > w[1].at_ms), "no out-of-order pair");
    assert!(e.windows(2).any(|w| w[0] == w[1]), "no duplicate");
}

#[test]
fn indexes_stay_inside_the_profile() {
    let p = Profile::edge();
    for e in generate(8, &p, win(0, 2)).unwrap() {
        match e.action {
            Action::Notification { app, .. } | Action::AppOpen { app, .. } => assert!(app < p.apps),
            Action::Sms { contact, .. } => assert!(contact < p.contacts),
            Action::Location { lat, lon } => assert!(lat.abs() <= 85.0 && lon.is_finite()),
            Action::Battery { .. } => {}
        }
        if let Action::AppOpen { session_ms, .. } = e.action {
            assert!((1000..=300_000).contains(&session_ms));
        }
    }
}

#[test]
fn identifier_width_follows_the_largest_index() {
    let mut p = Profile::standard();
    p.apps = 10;
    p.contacts = 3;
    assert_eq!(p.label("app", 7), "app-7");
    p.apps = 11;
    assert_eq!(p.label("app", 7), "app-07");
    p.apps = 100_000;
    assert_eq!(p.label("app", 7), "app-00007");
    assert_eq!(p.label("app", 99_999), "app-99999");
    p.apps = 1;
    p.contacts = 1;
    assert_eq!(p.id_width(), 1);
}

#[test]
fn a_bad_profile_is_refused_with_its_field() {
    let mut p = Profile::standard();
    p.sms_per_min = -1.0;
    assert!(generate(1, &p, win(0, 1)).unwrap_err().to_string().contains("sms_per_min"));
    let mut p = Profile::standard();
    p.session_secs = (9, 1);
    assert!(p.validate().is_err());
    let mut p = Profile::standard();
    p.apps = 0;
    assert!(p.validate().is_err());
    p = Profile::standard();
    p.swap_prob = 1.5;
    assert!(p.validate().is_err());
    p = Profile::standard();
    p.notifications_per_min = f64::NAN;
    assert!(p.validate().is_err());
}

#[test]
fn profiles_are_found_by_name() {
    for n in ["standard", "quiet", "edge"] {
        assert_eq!(Profile::named(n).unwrap().name, n);
        Profile::named(n).unwrap().validate().unwrap();
    }
    assert!(Profile::named("busy").is_none());
}

#[test]
fn rates_and_sizes_over_the_caps_are_refused_with_their_field() {
    type Set = fn(&mut Profile);
    let cases: [(&str, Set); 7] = [
        ("notifications_per_min", |p| p.notifications_per_min = 1e9),
        ("sms_per_min", |p| p.sms_per_min = MAX_PER_MIN + 1.0),
        ("app_opens_per_min", |p| p.app_opens_per_min = 1e9),
        ("battery_pct_per_min", |p| p.battery_pct_per_min = 1e9),
        ("burst_max", |p| p.burst_max = MAX_BURST + 1),
        ("apps", |p| p.apps = MAX_IDS + 1),
        ("contacts", |p| p.contacts = u32::MAX),
    ];
    for (field, set) in cases {
        let mut p = Profile::standard();
        set(&mut p);
        let e = generate(1, &p, win(0, 1)).unwrap_err().to_string();
        assert!(e.contains(field), "{field}: {e}");
    }
    let mut at_cap = Profile::standard();
    at_cap.notifications_per_min = MAX_PER_MIN;
    at_cap.burst_max = MAX_BURST;
    at_cap.validate().unwrap();
}

#[test]
fn a_seed_replays_to_the_same_timeline_on_every_host() {
    let w = Window { start_ms: 1_000, end_ms: 61_000 };
    let e = generate(2026, &Profile::standard(), w).unwrap();
    let text: String = e.iter().map(|e| format!("{} {:?}\n", e.at_ms, e.action)).collect();
    assert_eq!(text, GOLDEN, "{text}");
}

const GOLDEN: &str = "\
1000 Location { lat: 56.454350788140786, lon: -37.22985263461513 }
6000 Location { lat: 56.454404770989, lon: -37.22991099247264 }
11000 Location { lat: 56.45445726072991, lon: -37.22997365229316 }
16000 Location { lat: 56.454516112260734, lon: -37.23001373535276 }
21000 Location { lat: 56.45457864573284, lon: -37.23002569584438 }
26000 Location { lat: 56.45464151842368, lon: -37.23002376089877 }
26399 Notification { app: 12, id: 3802217036 }
28244 Notification { app: 23, id: 275625866 }
31000 Location { lat: 56.45470262566818, lon: -37.22999691818305 }
36000 Location { lat: 56.45476550728491, lon: -37.229997179279344 }
41000 Location { lat: 56.454826012721135, lon: -37.23002816656554 }
46000 Location { lat: 56.45488838106425, lon: -37.230042678586464 }
51000 Location { lat: 56.454950525682456, lon: -37.23002530546018 }
56000 Location { lat: 56.455010752563716, lon: -37.22999258915875 }
";
