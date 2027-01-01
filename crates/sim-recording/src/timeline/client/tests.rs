#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;
use crate::recording::manifest::{Clock, Device, Manifest, Origin, State};
use crate::timeline::lanes::{Data, Lane, layout_of};
use crate::timeline::list::{List, Role, Shape, Theme};

const S: u64 = 1_000_000_000;
const AGENT: Track = Track::Client(0);

thread_local! {
    /// How many lines were redacted on this thread.
    pub(crate) static SAID: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn track(name: &str) -> ClientTrack {
    ClientTrack { name: name.into(), file: client::file(name), ..ClientTrack::default() }
}

fn manifest(tracks: Vec<ClientTrack>, end_ns: u64) -> Manifest {
    let mut m = Manifest::new("r".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
    m.tracks.client = tracks;
    m.span.t1_ns = end_ns;
    m.state = State::Complete;
    m
}

fn row(v: Value) -> ClientRow {
    serde_json::from_value(v).unwrap()
}

/// A recording of ten seconds whose one client track has these rows.
fn agent(rows: impl IntoIterator<Item = Value>) -> Data {
    let mut d = Data::default();
    d.set_clients(&manifest(vec![track("agent")], 10 * S));
    for r in rows {
        d.push_client(0, &row(r));
    }
    d.finish();
    d
}

fn span(from: u64, to: u64, title: &str) -> Value {
    json!({"t": from * S, "kind": "span", "d": (to - from) * S, "title": title})
}

fn view() -> View {
    View::new(10 * S, 100.0)
}

/// Each row's title and the row of the lane it is in.
fn placed(d: &Data) -> Vec<(&str, u8)> {
    let c = &d.clients[0];
    c.items.items.iter().zip(&c.rows).map(|(i, r)| (i.text.as_str(), *r)).collect()
}

fn drawn(d: &Data, view: &View) -> List {
    let mut list = List::default();
    let lanes: Vec<Lane> = layout_of(d, &Track::ALL, 2.0);
    list.draw(view, d, &lanes, &Theme::default());
    list
}

/// The words in the lanes: the ruler's are above them.
fn words(list: &List) -> Vec<&str> {
    let text = |s: &'_ Shape| matches!(s, Shape::Text { at, .. } if at[1] >= 16.0);
    list.shapes.iter().filter(|s| text(s)).map(|s| if let Shape::Text { text, .. } = s { text.as_str() } else { "" }).collect()
}

fn hit_at(d: &Data, seconds: f32, row: u8) -> Hit {
    let rows = f32::from(d.clients[0].row_count());
    lanes::hit(&view(), d, AGENT, seconds * 10.0, (f32::from(row) + 0.5) / rows)
}

#[test]
fn a_track_has_a_lane_with_its_label_and_color_under_the_others() {
    let mut agent = track("agent");
    (agent.label, agent.color) = (Some("The agent".into()), Some("#3366FF".into()));
    let mut other = track("other");
    other.color = Some("red".into());
    let foreign = ClientTrack { file: "logs/a.jsonl".into(), ..track("foreign") };
    let mut d = Data::default();
    d.set_clients(&manifest(vec![agent, foreign, other], 10 * S));
    d.finish();
    let shown: Vec<_> = layout_of(&d, &[], 2.0).iter().map(|l| l.track).collect();
    assert_eq!(shown[shown.len() - 3..], [Track::Markers, AGENT, Track::Client(2)], "one of another track's file is none");
    assert_eq!((d.lane_label(AGENT), d.lane_name(AGENT).as_ref()), ("The agent", "client:agent"));
    assert_eq!((d.lane_label(Track::Client(2)), d.lane_label(Track::Logs), d.lane_name(Track::Logs).as_ref()), ("other", "Logs", "logs"));
    assert_eq!((d.clients[0].color, d.clients[2].color), (Some([0x33, 0x66, 0xff]), None));
    assert!(d.tracks().all(|t| d.lane_named(&d.lane_name(t)) == Some(t)));
    assert_eq!((d.lane_named("client:none"), d.lane_named("client")), (None, None));
    let hidden: Vec<_> = layout_of(&d, &[AGENT], 2.0).iter().map(|l| l.track).collect();
    assert!(!hidden.contains(&AGENT) && hidden.len() + 1 == shown.len(), "a hidden one has no place");
}

#[test]
fn more_tracks_than_a_recording_has_get_no_lane() {
    let mut d = Data::default();
    d.set_clients(&manifest((0..300).map(|i| track(&format!("t{i}"))).collect(), S));
    assert_eq!((d.clients.len(), d.tracks().count()), (client::MAX_TRACKS, Track::ALL.len() + client::MAX_TRACKS));
    assert!(d.push_client(299, &row(json!({"t": 0}))), "a row of one is nothing to the timeline");
}

#[test]
fn spans_nest_by_time_and_what_only_overlaps_takes_a_free_row() {
    let d = agent([
        // The outer one is written after the one it begins with.
        span(1, 3, "first"),
        span(1, 6, "outer"),
        span(2, 3, "inner"),
        span(4, 5, "second"),
        // It outlives `outer`, so it isn't in it.
        span(5, 8, "over"),
        span(7, 8, "in over"),
        span(8, 9, "after"),
    ]);
    let want = [("first", 1), ("outer", 0), ("inner", 2), ("second", 1), ("over", 1), ("in over", 2), ("after", 0)];
    assert_eq!(placed(&d), want);
    assert_eq!((d.clients[0].row_count(), d.lane_height(AGENT)), (3, 30.0));
    let bars: Vec<_> = glyphs(&view(), &d.clients[0]).iter().map(|g| (g.row, g.c0, g.c1)).collect();
    assert_eq!(bars, [(0, 10, 59), (0, 80, 89), (1, 10, 29), (1, 40, 79), (2, 20, 29), (2, 70, 79)]);
}

#[test]
fn messages_logs_and_points_are_dots_above_the_spans() {
    let d = agent([
        json!({"t": S, "kind": "text", "role": "user", "body": "Check\nthe  settings"}),
        json!({"t": 2 * S, "kind": "log", "level": "error", "source": "harness", "body": "no answer"}),
        json!({"t": 3 * S, "kind": "point", "title": "seen"}),
        json!({"t": 4 * S, "kind": "gesture"}),
        json!({"t": 0, "kind": "call", "d": 5 * S, "title": "tap", "ok": false, "error": "404"}),
    ]);
    let want = [("tap · failed: 404", 1), ("user: Check the settings", 0), ("error harness: no answer", 0), ("seen", 0), ("gesture", 0)];
    assert_eq!(placed(&d), want);
    let list = drawn(&d, &view());
    let role = |s: &Shape| matches!(s.role(), Role::Dot(..) | Role::Bar(..)).then(|| s.role());
    let roles: Vec<_> = list.shapes.iter().filter_map(role).collect();
    let dot = |tone| Role::Dot(AGENT, tone);
    let (plain, failed) = (Tone::Plain, Tone::Failed);
    assert_eq!(roles, [Role::Bar(AGENT, failed), dot(plain), dot(failed), dot(plain), dot(plain)]);
}

#[test]
fn an_open_span_ends_where_it_was_closed_or_with_the_recording() {
    let d = agent([
        json!({"t": S, "kind": "call", "id": "a", "open": true, "title": "tap"}),
        json!({"t": 2 * S, "kind": "end", "id": "a", "ok": false, "error": "gone"}),
        json!({"t": 3 * S, "kind": "span", "id": "a", "open": true, "title": "wait"}),
        json!({"t": 9 * S, "kind": "span", "d": 5 * S, "title": "long"}),
        json!({"t": 9 * S, "kind": "end", "id": "none"}),
    ]);
    let rows: Vec<_> = d.clients[0].items.items.iter().map(|i| (i.t / S, i.end / S, i.text.as_str(), i.tone)).collect();
    assert_eq!(rows, [(1, 2, "tap · failed: gone", Tone::Failed), (3, 10, "wait", Tone::Plain), (9, 10, "long", Tone::Plain)]);
    let hit = hit_at(&d, 7.0, 0);
    assert_eq!((hit.target, hit.text.as_str()), (Target::Row(AGENT, 1), "wait · 0:03.0 for 7.0 s (still open)"));
    assert!(!hit_at(&d, 1.5, 0).text.contains("open"));
    assert_eq!(d.clients[0].note, None, "an end of nothing is a row that can be read");
}

/// The manifest of a recording that is still being made may say it ends before its rows.
#[test]
fn in_a_recording_that_goes_on_an_open_span_runs_to_the_last_row() {
    let end = |state: State| {
        let mut m = manifest(vec![track("agent")], S);
        m.state = state;
        let mut d = Data::default();
        d.set_clients(&m);
        d.push_client(0, &row(json!({"t": S / 2, "kind": "span", "open": true, "title": "run"})));
        d.push_log((4 * S) as i64, "I");
        d.finish();
        // Rows that come later move it on, and nothing else changes.
        d.push_client(0, &row(json!({"t": 6 * S, "kind": "point", "title": "p"})));
        d.finish();
        (d.end_ns(), d.clients[0].items.items[0].end, d.clients[0].items.items[0].text.clone())
    };
    assert_eq!(end(State::Recording), (6 * S, 6 * S, "run".into()));
    assert_eq!(end(State::Complete), (S, S, "run".into()));
}

#[test]
fn spans_too_deep_for_the_lane_are_counted() {
    let mut rows: Vec<_> = (0..7).map(|i| span(i, 10, &format!("s{i}"))).collect();
    rows.push(json!({"t": 0, "kind": "point", "title": "p"}));
    let d = agent(rows);
    let lane = &d.clients[0];
    assert_eq!(placed(&d).iter().map(|p| p.1).collect::<Vec<_>>(), [1, 0, 2, 3, 4, 5, 5, 5]);
    assert_eq!((lane.row_count(), lane.deep_row(), lane.height()), (6, Some(5), 60.0));
    let list = drawn(&d, &view());
    assert_eq!(words(&list), ["+3"]);
    let hit = hit_at(&d, 9.0, 5);
    assert_eq!(hit.target, Target::Row(AGENT, 7), "the innermost of them");
    assert!(hit.text.starts_with("s6 · ") && hit.text.ends_with(" (+2 near)"), "{}", hit.text);
    // Each is counted once, however many columns it covers, and only those on screen.
    let mut v = view();
    v.show_range(4 * S, 5 * S + S / 2);
    assert_eq!(words(&drawn(&d, &v)), ["+2"]);
    // Where there is no room for a number there is a bar.
    let narrow = View::new(10 * S, 20.0);
    let list = drawn(&d, &narrow);
    assert_eq!(words(&list), Vec::<&str>::new());
    assert_eq!(list.shapes.iter().filter(|s| matches!(s.role(), Role::Bar(..))).count(), 5);
}

#[test]
fn what_cant_be_read_is_said_in_the_lane_and_the_rest_drawn() {
    let mut damaged = track("agent");
    damaged.count = 5;
    let mut d = Data::default();
    d.set_clients(&manifest(vec![damaged, track("gone"), track("torn")], 10 * S));
    d.push_client(0, &row(span(1, 3, "a")));
    d.push_client(0, &row(json!({"t": 4 * S, "kind": "end", "id": "none"})));
    d.clients[1].cant_read("client/gone.jsonl: password=hunter22 not found\nmore");
    d.push_client(2, &row(span(1, 3, "b")));
    d.clients[2].unread = 1;
    d.finish();
    let list = drawn(&d, &View::new(10 * S, 400.0));
    let want = [
        "Can't read 3 of this track's 5 rows",
        "Can't read this track: client/gone.jsonl: password=[redacted] not found",
        "Can't read 1 of this track's 2 rows",
    ];
    assert_eq!(words(&list), want);
    assert_eq!(list.shapes.iter().filter(|s| matches!(s.role(), Role::Bar(..))).count(), 2);
    let hit = hit_at(&d, 5.0, 1);
    assert_eq!((hit.text.as_str(), hit.target), (want[0], Target::Time));
    assert_eq!(hit_at(&d, 2.0, 0).target, Target::Row(AGENT, 0));
}

/// A hit is a row by its number, which the program's own id goes with.
#[test]
fn a_hit_names_the_track_and_the_row() {
    let d = agent([
        json!({"t": 5 * S, "at": 4 * S, "kind": "point", "id": "late", "title": "late"}),
        json!({"t": 0, "kind": "span", "id": "run", "d": 9 * S, "title": "run"}),
        json!({"t": 2 * S, "kind": "call", "id": "c1", "parent": "run", "d": S, "title": "tap"}),
    ]);
    let found = |seconds, row| match hit_at(&d, seconds, row).target {
        Target::Row(track, i) => d.client(track).unwrap().id(i),
        _ => None,
    };
    assert_eq!([found(4.0, 0), found(2.5, 1), found(2.5, 2)], [Some("late"), Some("run"), Some("c1")]);
    assert_eq!([found(8.0, 0), found(8.0, 2)], [None, None]);
    let hit = hit_at(&d, 2.5, 2);
    assert_eq!((hit.t, hit.text.as_str()), (2_500_000_000, "tap · 0:02.0 for 1.0 s"), "a click in a span stays where it was");
    assert_eq!(hit_at(&d, 3.8, 0).t, 4 * S, "beside a dot it goes to it");
    assert_eq!(lanes::hit(&view(), &Data::default(), AGENT, 5.0, 0.5).target, Target::Time);
}

/// A program goes on a moment longer than the recording.
#[test]
fn rows_after_the_end_are_at_the_end() {
    let d = agent([json!({"t": 10 * S, "at": 11 * S, "kind": "point", "title": "report"}), json!({"t": S, "kind": "point"})]);
    let of = |v: &View| glyphs(v, &d.clients[0]).iter().map(|g| g.c0).collect::<Vec<_>>();
    assert_eq!(of(&view()), [10, 99]);
    let hit = hit_at(&d, 9.9, 0);
    assert_eq!((hit.target, hit.text.as_str()), (Target::Row(AGENT, 1), "report · 0:11.0"));
    assert_eq!(hit_at(&d, 9.0, 0).target, Target::Time);
    let mut v = view();
    v.show_range(0, 5 * S);
    assert_eq!(of(&v).len(), 1, "and nowhere else");
}

/// The texts are those `recording_events` gives for the same row.
#[test]
fn names_and_texts_are_redacted_as_the_rows_a_program_reads() {
    let mut named = track("agent");
    named.label = Some("run token=sekret-label".into());
    let rows = [
        json!({"t": 1, "kind": "text", "role": "user", "body": "use password=sekret-body now"}),
        json!({"t": 2, "kind": "call", "id": "token=sekret-id", "title": "GET https://a:sekret-url@x.test/", "ok": false,
            "error": "{\"api_key\":\"sekret-error\"}"}),
        json!({"t": 3, "kind": "call", "id": "e", "open": true, "title": "t"}),
        json!({"t": 4, "kind": "end", "id": "e", "error": "Bearer sekret-end"}),
        // The secret begins before the line is cut and ends after it.
        json!({"t": 5, "kind": "text", "body": format!("{} password=sekret-{}", "x ".repeat(55), "y".repeat(300))}),
    ];
    let shown = |redact_first: bool| {
        let mut d = Data::default();
        d.set_clients(&manifest(vec![named.clone()], 10));
        for r in &rows {
            d.push_client(0, &row(if redact_first { redact::redact_client_row(r) } else { r.clone() }));
        }
        d.finish();
        let c = d.clients.remove(0);
        let texts: Vec<_> = c.items.items.iter().map(|i| i.text.clone()).collect();
        (c.label.clone(), texts, c.own.iter().map(|own| own.id.clone()).collect::<Vec<_>>())
    };
    let once = shown(false);
    assert!(!format!("{once:?}").contains("sekret"), "{once:?}");
    assert!(once.1[0].starts_with("user: use password=") && once.1[1].starts_with("GET https://") && once.0.starts_with("run token="));
    let theirs = redact::redact_client_row(&rows[1]);
    assert_eq!(once.2[1].as_deref(), theirs["id"].as_str());
    assert_eq!(shown(true).1, once.1, "a page's rows, which are redacted already, read the same");
}

#[test]
fn a_text_is_one_short_line() {
    let d = agent([json!({"t": 1, "kind": "point", "title": format!("a\u{7}\n\tb {}", "é".repeat(500))})]);
    let text = &d.clients[0].items.items[0].text;
    assert!(text.starts_with("a b é") && text.ends_with('…') && text.chars().count() == MAX_TEXT + 1, "{text}");
}

/// A client's rows, `n` of them over ten seconds: every fifth is a message, some never end, most overlap.
fn busy(n: u64) -> Data {
    agent((0..n).map(|i| {
        let t = i * (10 * S / n);
        match i % 5 {
            0 => json!({"t": t, "kind": "text", "role": "user", "body": "hello"}),
            1 if i % 1000 == 1 => json!({"t": t, "kind": "span", "open": true, "title": "never ends"}),
            _ => json!({"t": t, "kind": "call", "d": (i * 7919) % (3 * S), "title": "call", "ok": i % 7 > 0}),
        }
    }))
}

/// As the other lanes: the list's length follows the width, however many rows there are.
#[test]
fn a_hundred_thousand_rows_make_no_more_shapes_than_columns() {
    let d = busy(100_000);
    let lane = &d.clients[0];
    assert_eq!((lane.items.len(), lane.row_count()), (100_000, 6));
    for width in [1.0, 50.0, 700.0] {
        let mut v = View::new(10 * S, width);
        for _ in 0..4 {
            let drawn = drawn(&d, &v);
            let own = drawn.shapes.iter().filter(|s| matches!(s.role(), Role::Bar(..) | Role::Dot(..))).count();
            assert!(own <= 6 * v.columns() && words(&drawn).len() <= v.columns(), "{own} shapes over {width} columns");
            v.zoom(5.0, width / 3.0);
        }
    }
}

/// A span is counted where it begins and ends; walking each one's columns gives the same bars.
#[test]
fn bars_are_what_walking_every_column_of_every_span_gives() {
    let d = busy(700);
    let lane = &d.clients[0];
    let mut v = View::new(10 * S, 150.0);
    for _ in 0..4 {
        let glyphs = glyphs(&v, lane);
        for row in 0..lane.row_count() {
            let mut want = vec![None; v.columns()];
            let mut spans = 0;
            for (i, r) in lane.items.items.iter().zip(&lane.rows).filter(|(i, r)| **r == row && i.end > i.t) {
                if i.t < v.t1() && i.end > v.t0() {
                    want[v.clamp_column(i.t)..=v.clamp_column(i.end - 1)].iter_mut().for_each(|c| worst(c, i.tone));
                    spans += u32::from(Some(*r) == lane.deep_row());
                }
            }
            let mine: Vec<_> = glyphs.iter().filter(|g| g.bar && g.row == row).collect();
            if Some(row) == lane.deep_row() {
                let covered: usize = mine.iter().map(|g| g.c1 - g.c0 + 1).sum();
                assert_eq!((covered, mine.iter().map(|g| g.count).sum()), (want.iter().flatten().count(), spans), "{v:?}");
            } else {
                let mut bars = Vec::new();
                runs(&want, row, true, true, &mut bars);
                assert_eq!(mine, bars.iter().collect::<Vec<_>>(), "{v:?}");
            }
        }
        v.zoom(4.0, 60.0);
    }
}

/// What a scrub costs beside the other lanes' 100,000 rows (`list`'s `draw_cost`):
/// `cargo test -p simee-recording --release -- --ignored client_draw_cost --nocapture`.
#[test]
#[ignore = "a measurement"]
fn client_draw_cost() {
    let start = std::time::Instant::now();
    let d = busy(100_000);
    println!("100,000 rows made and read: {:?}", start.elapsed());
    let (lanes, theme, mut list) = (layout_of(&d, &Track::ALL, 2.0), Theme::default(), List::default());
    for width in [800.0, 1600.0] {
        let view = View::new(10 * S, width);
        let start = std::time::Instant::now();
        (0..200).for_each(|_| list.draw(&view, &d, &lanes, &theme));
        println!("100,000 client rows, {width} columns: {:?} per draw, {} shapes", start.elapsed() / 200, list.shapes.len());
    }
}

#[test]
fn a_rows_text_is_redacted_as_it_is_read() {
    let rows = [
        (json!({"kind": "text", "body": "the pass\u{1}word=hunter2"}), "the password=[redacted]"),
        (json!({"kind": "text", "body": "to\u{202e}ken: hunter2 \u{2066}x"}), "token: [redacted] x"),
        (json!({"kind": "text", "body": "password:\n\n hunter2"}), "password: [redacted]"),
        (json!({"kind": "point", "title": "open /Us\u{7}ers/ann/x"}), "open ~/x"),
        (json!({"kind": "text", "role": "password", "body": "hunter2"}), "password: [redacted]"),
        (json!({"kind": "log", "level": "info", "source": "api_key", "body": "hunter2"}), "info api_key: [redacted]"),
        (json!({"kind": "text", "role": "Bearer", "level": "hunter2", "body": "x"}), "Bearer [redacted] x"),
        (json!({"kind": "text", "role": "tokenizer", "body": "ready"}), "tokenizer: ready"),
        (json!({"kind": "call", "title": "log in", "error": "secret\u{200b}:\nhunter2"}), "log in · failed: secret: [redacted]"),
        (json!({"kind": "call", "title": "\u{1}\u{202e}", "body": "said"}), "said"),
    ];
    let d = agent(rows.iter().enumerate().map(|(i, (row, _))| {
        let mut row = row.clone();
        row["t"] = json!(i);
        row
    }));
    let want: Vec<_> = rows.iter().map(|(_, text)| *text).collect();
    assert_eq!(placed(&d).iter().map(|p| p.0).collect::<Vec<_>>(), want);
}

#[test]
fn a_label_that_shows_nothing_gives_way_to_the_name() {
    let named = |name: &str, label: &str| label_of(ClientTrack { label: Some(label.into()), ..track(name) });
    fn label_of(track: ClientTrack) -> String {
        label(&track)
    }
    assert_eq!(named("agent", "\u{1}\u{202e} \n"), "agent");
    assert_eq!(named("a\nb\u{202e}\u{0}", ""), "a b", "nor is a name shown as a manifest from elsewhere has it");
    assert_eq!(named("\u{1}", "\u{1}"), "client");
    assert_eq!(named("agent", "to\u{1}ken=\nhunter2"), "token= [redacted]");
}

/// A manifest from elsewhere may name two tracks alike: each is hidden, hit and read as its own.
#[test]
fn tracks_of_one_name_are_told_apart() {
    let mut d = Data::default();
    d.set_clients(&manifest(["a", "a", "a (3)", "a", "b"].map(track).into(), 10 * S));
    for i in 0..5 {
        d.push_client(i, &row(json!({"t": S, "kind": "point", "title": format!("row {i}")})));
    }
    d.finish();
    let names: Vec<_> = (0..5).map(|i| d.lane_name(Track::Client(i)).into_owned()).collect();
    assert_eq!(names, ["client:a", "client:a (2)", "client:a (3)", "client:a (4)", "client:b"]);
    for (i, name) in names.iter().enumerate() {
        let track = Track::Client(i as u8);
        assert_eq!((d.lane_named(name), d.items(track).unwrap().items[0].text.as_str()), (Some(track), format!("row {i}").as_str()));
    }
}
