use rune::{Key, Runtime};
use serde_json::{Value, json};
use sim_recording::recording::Manifest;
use sim_recording::recording::manifest::{Clock, Device, LogTrack, Origin};
use sim_recording::timeline::{Anchor, Track, row_at};

use super::*;
use crate::registry::testing::{info, key, settle, window};

fn manifest(sources: &[&str]) -> Value {
    let mut m = Manifest::new(
        "r1".into(),
        Device { id: "d".into(), ..Default::default() },
        Origin::default(),
        Clock::start("CLOCK_MONOTONIC", 0, 0),
    );
    m.tracks.logs =
        sources.iter().map(|s| LogTrack { source: (*s).into(), file: format!("logs/{s}.jsonl"), ..Default::default() }).collect();
    serde_json::to_value(m).unwrap()
}

/// `recording` and `recording_events` over a small recording, `q` applied as the API applies it.
fn fake(calls: &mut Vec<Value>, method: &str, p: &Value) -> Result<Value, String> {
    calls.push(json!({"method": method, "p": p}));
    if method == "recording" {
        return Ok(manifest(&["logcat", "kernel"]));
    }
    let rows: Vec<Value> = match (p["track"].as_str(), p["source"].as_str()) {
        (Some("events"), _) => vec![
            json!({"t": 10, "track": "input", "type": "tap", "src": "api", "args": {"x": 1}}),
            json!({"t": 20, "d": 300_000_000, "track": "input", "type": "swipe", "src": "api", "args": {}}),
            json!({"t": 30, "track": "nope", "type": "x", "src": "api", "args": {}}),
            json!({"t": 40, "track": "marker", "type": "marker", "src": "api", "args": {"label": "cart"}}),
        ],
        (Some("logs"), Some("logcat")) => vec![
            json!({"t": 5, "lvl": "I", "tag": "A", "pid": 1, "msg": "fine"}),
            json!({"t": 25, "lvl": "E", "tag": "B", "pid": 1, "msg": "boom error"}),
        ],
        (Some("logs"), Some("kernel")) => vec![json!({"t": 15, "lvl": "W", "tag": "K", "pid": 0, "msg": "error-ish"})],
        (Some("network"), _) => vec![
            json!({"t": 50, "end": 90, "method": "POST", "url": "https://x.test/b", "status": 500}),
            json!({"t": 10, "end": 30, "method": "GET", "url": "https://x.test/a", "status": 200}),
        ],
        _ => Vec::new(),
    };
    let q = p["q"].as_str().map(str::to_lowercase);
    let rows: Vec<Value> =
        rows.into_iter().filter(|r| q.as_ref().is_none_or(|q| r.to_string().to_lowercase().contains(q.as_str()))).collect();
    Ok(json!({"rows": rows, "next_cursor": null}))
}

#[test]
fn each_list_reads_its_track_with_the_search_in_the_query() {
    let mut calls = Vec::new();
    let ev = read(&mut |m: &str, p: &Value| fake(&mut calls, m, p), "r1", Which::Events, "ignored").unwrap();
    let rows: Vec<_> = ev.rows.iter().map(|r| (r.t, r.track, r.text.as_str(), r.tail.as_str())).collect();
    assert_eq!(rows, [(10, Track::Input, "tap x=1", ""), (20, Track::Input, "swipe", "300 ms"), (40, Track::Markers, "cart", "")]);
    assert!(calls.iter().all(|c| c["p"].get("q").is_none()), "the Events pane has no search");

    let mut calls = Vec::new();
    let logs = read(&mut |m: &str, p: &Value| fake(&mut calls, m, p), "r1", Which::Logs, "error").unwrap();
    let rows: Vec<_> = logs.rows.iter().map(|r| (r.t, r.kind.as_str(), r.text.as_str(), r.tone)).collect();
    assert_eq!(
        rows,
        [(15, "W", "[kernel] K: error-ish", Tone::Redirect), (25, "E", "[logcat] B: boom error", Tone::Failed)],
        "both sources, by time"
    );
    let pages: Vec<_> =
        calls.iter().filter(|c| c["method"] == "recording_events").map(|c| (c["p"]["source"].clone(), c["p"]["q"].clone())).collect();
    assert_eq!(pages, [(json!("logcat"), json!("error")), (json!("kernel"), json!("error"))]);

    let net = read(&mut |m: &str, p: &Value| fake(&mut Vec::new(), m, p), "r1", Which::Network, "").unwrap();
    let rows: Vec<_> = net.rows.iter().map(|r| (r.t, r.kind.as_str(), r.tail.as_str(), r.tone)).collect();
    assert_eq!(rows, [(10, "GET", "200 · 0 µs", Tone::Ok), (50, "POST", "500 · 0 µs", Tone::ServerError)], "by start");
    assert_eq!(net.flows[1].url, "https://x.test/b", "each row's flow");
    assert!(!net.cut);
}

#[test]
fn a_list_stops_at_its_most_rows_and_says_so() {
    let mut page = 0u64;
    let mut call = |_: &str, _: &Value| -> Result<Value, String> {
        page += 1;
        let rows: Vec<Value> = (0..1000).map(|i| json!({"t": page * 1000 + i, "end": 0, "method": "GET", "url": "u"})).collect();
        Ok(json!({"rows": rows, "next_cursor": format!("{page}")}))
    };
    let r = read(&mut call, "r1", Which::Network, "").unwrap();
    assert!(r.cut);
    assert_eq!(r.rows.len(), MAX_ROWS);
    let mut list = List::default();
    list.take(String::new(), Ok(r));
    assert!(list.status.as_deref().is_some_and(|s| s.contains("search to narrow")));
}

fn shown(rt: &Runtime<crate::State>) -> &crate::player::PlaybackSession {
    rt.state.player.shown().expect("a recording plays")
}

fn press(rt: &mut Runtime<crate::State>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn a_seek_from_an_events_row_moves_the_cursor_the_other_lists_and_the_timeline() {
    let mut rt = window(SCENES[0].1);
    let row = 3;
    press(&mut rt, &row_key(Which::Events, row));
    let p = shown(&rt);
    let r = p.recorded.as_ref().unwrap();
    let ev = &r.events.rows[row];
    assert_eq!(p.cursor.t_ns, ev.t);
    assert_eq!(p.cursor.anchor, Some(Anchor { track: ev.track, line: row }));
    assert_eq!(r.events.highlighted(Which::Events, &p.cursor), Some(row));
    assert_eq!(r.logs.highlighted(Which::Logs, &p.cursor), row_at(&r.logs.times, ev.t), "the Logs list's row at that time");
    assert_eq!(r.network.highlighted(Which::Network, &p.cursor), row_at(&r.network.times, ev.t));
    let x = p.timeline.as_ref().unwrap().view.x_of(ev.t);
    assert!(x > 0.0, "the timeline's playhead is there too ({x})");
    assert_eq!(info(&rt, "playback-time").and_then(|e| e.text).map(|t| t.starts_with(&sim_recording::playback::clock(ev.t))), Some(true));
}

#[test]
fn rows_sharing_a_time_keep_the_selected_one_lit() {
    let mut rt = window(SCENES[0].1);
    // Two events at one time: the second is selected, and it stays the lit one.
    if let Some(p) = rt.state.player.shown_mut() {
        let r = p.recorded.as_mut().unwrap();
        let t = r.events.rows[1].t;
        r.events.rows[2].t = t;
        r.events.times[2] = t;
        r.events.generation += 1;
    }
    settle(&mut rt);
    press(&mut rt, &row_key(Which::Events, 1));
    let p = shown(&rt);
    assert_eq!(p.recorded.as_ref().unwrap().events.highlighted(Which::Events, &p.cursor), Some(1), "not the last at that time");
}

#[test]
fn a_wheel_detaches_the_list_and_its_follow_chip_attaches_it_again() {
    let mut rt = window(SCENES[0].1);
    assert!(rt.find(&follow_key(Which::Events)).is_none(), "following from the start");
    let (x, y) = rt.find(&scroll_key(Which::Events)).unwrap();
    rt.wheel_xy(x, y, 0.0, -60.0);
    settle(&mut rt);
    assert!(!shown(&rt).recorded.as_ref().unwrap().events.follow.attached());
    press(&mut rt, &follow_key(Which::Events));
    assert!(shown(&rt).recorded.as_ref().unwrap().events.follow.attached());
    assert!(rt.find(&follow_key(Which::Events)).is_none());
    // A seek from the list attaches it too.
    let (x, y) = rt.find(&scroll_key(Which::Events)).unwrap();
    rt.wheel_xy(x, y, 0.0, -60.0);
    settle(&mut rt);
    press(&mut rt, &row_key(Which::Events, 2));
    assert!(shown(&rt).recorded.as_ref().unwrap().events.follow.attached());
}

#[test]
fn a_following_list_scrolls_to_the_row_at_the_cursor() {
    let mut rt = window(SCENES[2].1);
    let last = shown(&rt).recorded.as_ref().unwrap().logs.rows.len() - 1;
    assert!(rt.find(&row_key(Which::Logs, last)).is_none(), "far down the list");
    let t = shown(&rt).recorded.as_ref().unwrap().logs.rows[last].t;
    rt.state.player.shown_mut().unwrap().cursor.seek(t);
    settle(&mut rt);
    assert!(rt.find(&row_key(Which::Logs, last)).is_some(), "scrolled into view");
    // Detached, a seek elsewhere doesn't scroll it.
    let (x, y) = rt.find(&scroll_key(Which::Logs)).unwrap();
    rt.wheel_xy(x, y, 0.0, 200.0);
    settle(&mut rt);
    rt.state.player.shown_mut().unwrap().cursor.seek(0);
    settle(&mut rt);
    assert!(rt.find(&row_key(Which::Logs, 0)).is_none(), "stays where the wheel left it");
}

#[test]
fn arrows_in_a_list_step_its_rows() {
    let mut rt = window(SCENES[4].1);
    // The list follows the cursor: the rows around the lit one are in view.
    let lit = {
        let p = shown(&rt);
        p.recorded.as_ref().unwrap().network.highlighted(Which::Network, &p.cursor).unwrap()
    };
    press(&mut rt, &row_key(Which::Network, lit - 1));
    assert_eq!(shown(&rt).cursor.anchor, Some(Anchor { track: Track::Network, line: lit - 1 }));
    key(&mut rt, Key::Down);
    let p = shown(&rt);
    let net = &p.recorded.as_ref().unwrap().network;
    assert_eq!(p.cursor.anchor, Some(Anchor { track: Track::Network, line: lit }));
    assert_eq!(p.cursor.t_ns, net.rows[lit].t);
    assert!(info(&rt, "rec-network-detail").is_some(), "the flow's detail");
    key(&mut rt, Key::Up);
    key(&mut rt, Key::Up);
    assert_eq!(shown(&rt).cursor.anchor.map(|a| a.line), Some(lit - 2));
}

fn api(_: &mut Session, m: &str, p: &Value) -> Result<Value, String> {
    fake(&mut Vec::new(), m, p)
}

#[test]
fn a_searched_logs_list_reads_again_and_its_rows_still_seek() {
    let mut rt = window(SCENES[2].1);
    rt.state.player.shown_mut().unwrap().recorded = Some(Recorded::open("r1", api, None));
    let until = |rt: &mut Runtime<crate::State>, what: &str, done: &dyn Fn(&List) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done(&shown(rt).recorded.as_ref().unwrap().logs) {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(1.0 / 60.0);
        }
        settle(rt);
    };
    until(&mut rt, "read", &|l| !l.reading && l.rows.len() == 3);
    rt.state.debug.recordings.finds.logs.text = "boom".into();
    until(&mut rt, "searched", &|l| !l.reading && l.applied == "boom");
    let logs = &shown(&rt).recorded.as_ref().unwrap().logs;
    assert_eq!(logs.rows.iter().map(|r| r.t).collect::<Vec<_>>(), [25]);
    press(&mut rt, &row_key(Which::Logs, 0));
    let p = shown(&rt);
    assert_eq!((p.cursor.t_ns, p.cursor.anchor), (25, Some(Anchor { track: Track::Logs, line: 0 })));
    rt.state.debug.recordings.finds.logs.text = "nothing like it".into();
    until(&mut rt, "searched again", &|l| !l.reading && l.applied == "nothing like it");
    assert!(info(&rt, "rec-logs-none").and_then(|e| e.text).is_some_and(|t| t.contains("nothing like it")));
}

#[test]
fn with_no_recording_playing_the_events_pane_says_how_to_get_one() {
    let rt = window(|s| {
        crate::sidebar::scene(s, crate::sidebar::PaneId::Events, true, true);
        s.selected = None;
    });
    assert!(info(&rt, "rec-events-empty").is_some());
    assert!(info(&rt, &scroll_key(Which::Events)).is_none());
}

#[test]
fn events_written_out_of_order_are_listed_by_time() {
    // A long call's row is written when it ends, stamped with its start: after a shorter one.
    let mut call = |m: &str, _: &Value| -> Result<Value, String> {
        assert_eq!(m, "recording_events");
        Ok(json!({"rows": [
            {"t": 100, "track": "marker", "type": "marker", "src": "api", "args": {"label": "m"}},
            {"t": 20, "d": 300, "track": "input", "type": "swipe", "src": "api"},
        ]}))
    };
    let r = read(&mut call, "rec", Which::Events, "").expect("read");
    let times: Vec<u64> = r.rows.iter().map(|r| r.t).collect();
    assert_eq!(times, vec![20, 100]);
}

// ----- the live source (#3442) ------------------------------------------------------------------

use sim_core::sdk_channel::view::{Entry as SdkEntry, parse_export};

fn live_window() -> Runtime<crate::State> {
    window(SCENES[6].1)
}

fn live(rt: &Runtime<crate::State>) -> &live::LiveSource {
    &rt.state.debug.recordings.finds.live
}

#[test]
fn live_rows_append_in_cursor_order_from_the_feeds_cursor() {
    static CALLS: Mutex<Vec<Value>> = Mutex::new(Vec::new());
    fn api(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        assert_eq!(method, "sdk_events");
        let mut calls = CALLS.lock().unwrap();
        calls.push(p.clone());
        let page = |kind: &str, seq: u64, line: &str| json!({"bundle_id": "b", "kind": kind, "seq": seq, "event": serde_json::from_str::<Value>(line).unwrap()});
        let nav = include_str!("../../../crates/sim-core/testdata/sdk/event-navigation.json");
        let crash = include_str!("../../../crates/sim-core/testdata/sdk/event-crash.json");
        Ok(match calls.len() {
            1 => json!({"events": [page("navigation", 1, nav)], "cursor": "c1", "dropped": 0, "connected": true}),
            2 => json!({"events": [page("crash", 2, crash)], "cursor": "c2", "dropped": 0, "connected": true}),
            _ => {
                drop(calls);
                std::thread::sleep(std::time::Duration::from_millis(20));
                json!({"events": [], "cursor": "c2", "dropped": 0, "connected": true})
            }
        })
    }
    let mut l = live::LiveSource::calling("d");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while l.feed.entries.len() < 2 {
        assert!(std::time::Instant::now() < deadline, "two events");
        l.poll(Some("d"), true, api, None);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let kinds: Vec<_> = l.shown().iter().filter_map(|e| if let SdkEntry::Event(r) = e { Some(r.kind.clone()) } else { None }).collect();
    assert_eq!(kinds, ["navigation", "crash"]);
    let calls = CALLS.lock().unwrap();
    assert_eq!((calls[0].get("cursor"), calls[1]["cursor"].as_str()), (None, Some("c1")), "each call asks from the last cursor");
    assert_eq!(calls[0]["device"], "d");
    // Nothing is asked while the pane isn't showing, and another device starts a feed of its own.
    drop(calls);
    let mut quiet = live::LiveSource::calling("d");
    quiet.poll(Some("d"), false, api, None);
    assert!(quiet.feed.entries.is_empty() && quiet.status.is_none());
    l.poll(Some("other"), false, api, None);
    assert_eq!((l.device.as_deref(), l.feed.entries.len()), (Some("other"), 0));
}

#[test]
fn the_kind_filter_and_the_search_narrow_the_rows() {
    let mut rt = live_window();
    assert!(info(&rt, &live::row_key(0)).and_then(|e| e.label).is_some_and(|l| l.starts_with("handled_exception")));
    assert_eq!(live(&rt).view.len(), 6, "five events and a gap");
    press(&mut rt, "sdk-kind-crash");
    settle(&mut rt);
    assert_eq!(live(&rt).view.len(), 2, "the crash and the gap");
    assert!(info(&rt, &live::row_key(0)).is_some() && info(&rt, &live::row_key(2)).is_none());
    assert!(info(&rt, "sdk-count").and_then(|e| e.text).is_some_and(|t| t.contains("1 of 5")));
    press(&mut rt, "sdk-kind-crash");
    rt.state.debug.recordings.finds.live.search.text = "reply".into();
    settle(&mut rt);
    let shown: Vec<_> = live(&rt).shown().iter().map(|e| matches!(e, SdkEntry::Gap(_))).collect();
    assert_eq!(shown, [false, true], "the notification and the gap");
    rt.state.debug.recordings.finds.live.search.text = "no such event".into();
    settle(&mut rt);
    assert!(info(&rt, "sdk-none").is_some());
}

#[test]
fn dropped_events_are_a_gap_row() {
    let rt = live_window();
    let gap = info(&rt, &live::row_key(3)).expect("the gap row, after the third event");
    assert_eq!(gap.role, "note");
    assert!(gap.label.is_some_and(|t| t.contains("7 events dropped")));
    assert!(info(&rt, &live::row_key(4)).is_some(), "the events go on after it");
}

#[test]
fn a_disconnected_device_says_so_instead_of_an_empty_list() {
    let mut rt = window(|s| {
        live_window_scene(s);
        let mut feed = sim_core::sdk_channel::view::Feed::default();
        feed.absorb(&json!({"events": [], "cursor": null, "dropped": 0, "connected": false})).unwrap();
        s.debug.recordings.finds.live = live::LiveSource::fixed("d", feed);
    });
    settle(&mut rt);
    assert!(info(&rt, "sdk-disconnected").and_then(|e| e.text).is_some_and(|t| t.contains("No SDK channel")));
    assert!(info(&rt, "sdk-rows").is_none() && info(&rt, "sdk-none").is_none());
}

fn live_window_scene(s: &mut crate::State) {
    (SCENES[6].1)(s);
}

#[test]
fn export_lines_parse_back_to_the_events_shown() {
    let mut rt = live_window();
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    press(&mut rt, "sdk-kind-crash");
    press(&mut rt, "sdk-kind-anr");
    settle(&mut rt);
    press(&mut rt, "sdk-export");
    let copied = clipboard.content().map(|c| c.text().to_owned()).expect("the export");
    let back = parse_export(&copied).unwrap();
    let want: Vec<_> =
        live(&rt).shown().into_iter().filter_map(|e| if let SdkEntry::Event(r) = e { Some(r.clone()) } else { None }).collect();
    assert_eq!(back.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["crash", "anr"]);
    assert_eq!(back, want, "the same events");
    assert!(info(&rt, "sdk-status").and_then(|e| e.text).is_some_and(|t| t.contains("Copied 2 events")));
}

#[test]
fn the_pane_says_which_source_it_shows() {
    let mut rt = live_window();
    assert_eq!(info(&rt, "events-source").and_then(|e| e.text).as_deref(), Some("Live SDK events"));
    assert!(info(&rt, "events-source-recording").is_none(), "no recording to switch to");
    let mut rt2 = window(SCENES[0].1);
    assert_eq!(info(&rt2, "events-source").and_then(|e| e.text).as_deref(), Some("Recording"));
    press(&mut rt2, "events-source-live");
    settle(&mut rt2);
    assert_eq!(info(&rt2, "events-source").and_then(|e| e.text).as_deref(), Some("Live SDK events"));
    press(&mut rt2, "events-source-recording");
    settle(&mut rt2);
    assert!(info(&rt2, &row_key(Which::Events, 0)).is_some());
    rt.frame(1.0 / 60.0);
}

#[test]
fn the_clock_is_the_utc_time_of_day() {
    assert_eq!(live::clock(1_700_000_000_300), "22:13:20.300");
    assert_eq!(live::clock(-1), "23:59:59.999");
}
