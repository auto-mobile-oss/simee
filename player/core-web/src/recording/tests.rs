#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

fn manifest(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut m = json!({
        "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d", "name": "Fold"}, "state": "recording",
        "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 0},
        "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
        "tracks": {"events": {"file": "events.jsonl"}, "perf": {"file": "perf/samples.jsonl"},
                   "client": [{"name": "agent", "label": "Agent", "color": "#ff0000", "file": "client/agent.jsonl"}]},
        "attachments": []
    });
    edit(&mut m);
    serde_json::to_vec(&m).unwrap()
}

fn event(t: u64, track: &str) -> String {
    format!("{{\"t\":{t},\"track\":\"{track}\",\"type\":\"tap\",\"src\":\"api\"}}\n")
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// How many bytes there are of each file.
fn have(r: &Recording) -> Vec<(String, u64)> {
    let of = |f: &Value| (f["path"].as_str().unwrap().to_owned(), f["have"].as_u64().unwrap());
    parsed(&r.files()).as_array().unwrap().iter().map(of).collect()
}

fn number(r: &Recording, path: &str) -> usize {
    have(r).iter().position(|f| f.0 == path).unwrap()
}

/// A live recording with an event, half of another, a sample and a client's row.
fn live() -> (Recording, String) {
    let mut r = Recording::new(&manifest(|_| {})).unwrap();
    let events = [event(100, "input"), event(200, "marker")].concat();
    for (path, text) in [
        ("events.jsonl", &events[..events.len() - 9]),
        ("perf/samples.jsonl", "{\"t\":50,\"m\":\"cpu.pct\",\"v\":1}\n"),
        ("client/agent.jsonl", "{\"t\":120,\"kind\":\"call\",\"id\":\"1\",\"open\":true,\"title\":\"tap\"}\n"),
    ] {
        let i = number(&r, path);
        // In two pieces.
        r.feed(i, 0, &text.as_bytes()[..7]).unwrap();
        r.feed(i, 7, &text.as_bytes()[7..]).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    (r, events)
}

#[test]
fn a_recording_that_has_grown_is_read_on_from_where_it_was() {
    let (mut r, events) = live();
    assert_eq!((r.count("input"), r.count("marker"), r.count("client:agent")), (Ok(1), Ok(0), Ok(1)));
    assert_eq!(r.cursor().duration_ns(), 120, "while it is made, its rows say how long it is");
    r.seek(110);
    r.set_rate(2.0);
    r.select_range(10, 90);
    r.play();

    r.update(&manifest(|_| {})).unwrap();
    let i = number(&r, "events.jsonl");
    assert_eq!(have(&r)[i].1 as usize, events.len() - 9);
    for path in ["perf/samples.jsonl", "client/agent.jsonl"] {
        assert_eq!(have(&r)[number(&r, path)].1, 0, "{path} may be another file by now");
    }
    assert_eq!(r.count("input"), Ok(1), "what is there is shown meanwhile");
    r.feed(i, (events.len() - 9) as u64, &events.as_bytes()[events.len() - 9..]).unwrap();
    assert_eq!(have(&r)[i].1 as usize, events.len());
    r.feed(i, events.len() as u64, event(300, "input").as_bytes()).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!((r.count("input"), r.count("marker"), r.count("client:agent")), (Ok(2), Ok(1), Ok(1)));
    assert_eq!(r.count("perf"), Ok(1), "it wasn't fetched, and stays as it was");
    let c = r.cursor();
    assert_eq!((c.t_ns, c.duration_ns(), c.speed, c.playing, c.range), (110, 300, 2.0, true, Some((10, 90))));
    let skipped: u64 = parsed(&r.files()).as_array().unwrap().iter().map(|f| f["skipped"].as_u64().unwrap()).sum();
    assert_eq!(skipped, 0, "the torn line is whole now");
}

#[test]
fn a_file_that_comes_whole_again_takes_the_place_of_the_old_one() {
    let (mut r, _) = live();
    r.update(&manifest(|_| {})).unwrap();
    let i = number(&r, "events.jsonl");
    r.feed(i, 0, event(1, "app").as_bytes()).unwrap();
    r.feed(i, event(1, "app").len() as u64, event(2, "app").as_bytes()).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!((r.count("app"), r.count("input"), r.count("client:agent")), (Ok(2), Ok(0), Ok(1)));
}

#[test]
fn a_file_that_is_named_twice_keeps_its_bytes_twice() {
    let log = json!({"source": "logcat", "file": "logs/logcat.jsonl"});
    let twice = manifest(|m| m["tracks"] = json!({"logs": [log, log]}));
    let mut r = Recording::new(&twice).unwrap();
    for i in 0..2 {
        r.feed(i, 0, b"{\"t\":1}\n").unwrap();
    }
    r.finish().unwrap();
    r.update(&twice).unwrap();
    r.finish().unwrap();
    assert_eq!(r.count("logs"), Ok(2));
}

#[test]
fn bytes_out_of_place_are_refused_by_file() {
    let mut r = Recording::new(&manifest(|_| {})).unwrap();
    let i = number(&r, "events.jsonl");
    r.feed(i, 0, b"{}").unwrap();
    for start in [0, 1, 3, u64::MAX] {
        let fault = r.feed(i, start, b"x").unwrap_err();
        assert_eq!((fault.kind, fault.file.as_deref()), ("format", Some("events.jsonl")), "{fault}");
    }
    assert_eq!(r.feed(99, 0, b"x").unwrap_err().kind, "missing");
    r.end(99).unwrap();
    r.finish().unwrap();
    assert_eq!(r.feed(i, 2, b"x").unwrap_err().kind, "missing");
    let (mut r, _) = live();
    r.update(&manifest(|_| {})).unwrap();
    assert_eq!(r.feed(number(&r, "events.jsonl"), 3, b"x").unwrap_err().kind, "format");
}

#[test]
fn a_manifest_that_is_refused_leaves_what_there_was() {
    let kind = |bytes: &[u8]| Recording::new(bytes).unwrap_err();
    assert_eq!((kind(b"{").kind, kind(b"{").file.as_deref()), ("format", Some("manifest.json")));
    assert_eq!(kind(&manifest(|m| m["schema_version"] = 9.into())).kind, "version");
    let (mut r, _) = live();
    assert_eq!(r.update(&manifest(|m| m["id"] = "rec-2".into())).unwrap_err().kind, "changed");
    assert_eq!(r.update(&manifest(|m| m["tracks"]["events"]["file"] = "../x".into())).unwrap_err().kind, "format");
    assert_eq!(r.count("input"), Ok(1));
}

#[test]
fn a_row_and_a_lane_say_what_the_files_say() {
    let (r, _) = live();
    let row = parsed(&r.row("client:agent", 0).unwrap().unwrap());
    assert_eq!((&row["tNs"], &row["summary"], &row["row"]["title"]), (&json!(120), &json!("tap"), &json!("tap")));
    let lanes = parsed(&r.lanes());
    let agent = lanes.as_array().unwrap().last().unwrap();
    assert_eq!(*agent, json!({"name": "client:agent", "label": "Agent", "color": "#ff0000", "client": 0, "count": 1}));
    assert_eq!(lanes[0]["client"], Value::Null);
    assert_eq!(r.row("input", 9), Ok(None));
    assert_eq!((r.time("input", 0), r.row_at("input", 99), r.nearest("input", 99)), (Ok(Some(100)), Ok(None), Ok(Some(0))));
    assert_eq!(r.count("weather").unwrap_err().kind, "missing");
    assert_eq!(parsed(&r.info())["live"], true);
}

#[test]
fn the_state_at_a_time_is_numbers() {
    let mut r = Recording::new(&manifest(|m| m["tracks"] = json!({"device_state": {"file": "device_state.jsonl"}}))).unwrap();
    let text = r#"{"t":100,"angle":0.0,"display":"outer","moving":true,"posture":"closed","rotation":90,"screen":"on"}
{"t":200,"angle":180.0,"display":"inner"}
{"t":300,"unknown":true}"#;
    r.feed(0, 0, text.as_bytes()).unwrap();
    r.end(0).unwrap();
    assert!(r.state_at(0).is_empty());
    r.finish().unwrap();
    assert_eq!(r.state_at(150), [100.0, 90.0, 1.0, 0.0, 0.0, 90.0, 0.0, 0.0]);
    let (inner, gone) = (r.state_at(200), r.state_at(u64::MAX));
    assert_eq!((inner[1], inner[3], inner[4].is_nan(), inner[6].is_nan()), (180.0, 1.0, true, true));
    assert_eq!((gone[0], gone[7], gone[1].is_nan()), (300.0, 1.0, true));
    let names = parsed(&crate::names());
    assert_eq!(
        (&names["displays"][1], &names["postures"][1], &names["screens"][2]),
        (&json!("inner"), &json!("half_open"), &json!("locked"))
    );
}

#[test]
fn a_frames_picture_and_a_displays_glass() {
    let picture = |t: u64, display: &str| json!({"t_ns": t, "display": display, "width": 10, "height": 20, "rect": {"x": 1, "y": 2, "width": 10, "height": 20}});
    let pictures = json!([picture(5, "outer"), picture(100, "inner"), picture(200, "outer")]);
    let video = json!({"state": "webm", "codec": "vp9", "width": 40, "height": 40, "pictures": pictures});
    let r = Recording::new(&manifest(|m| m["video"] = video)).unwrap();
    assert_eq!([0, 5, 99, 100, 300].map(|t| r.picture_at(t)), [0, 0, 0, 1, 2].map(Some));
    let glass = |t| (r.glass_at("outer", t), r.glass_at("inner", t));
    assert_eq!(
        [glass(0), glass(50), glass(150), glass(250)],
        [(None, None), (Some(50), None), (Some(99), Some(150)), (Some(250), Some(199))]
    );
    assert_eq!(parsed(&r.info())["video"]["pictures"][1]["rect"], json!([1, 2, 10, 20]));
    assert_eq!(Recording::new(&manifest(|_| {})).unwrap().picture_at(0), None);
}

#[test]
fn keys_move_the_playhead_and_leave_frames_to_the_video() {
    let (mut r, _) = live();
    r.reach(1_000);
    assert_eq!(r.cursor().duration_ns(), 1_000);
    assert_eq!((r.press("ArrowRight", true), r.cursor().t_ns), (Pressed::Done, 100), "the next event");
    assert_eq!((r.press("End", false), r.cursor().t_ns), (Pressed::Done, 1_000));
    r.press(" ", false);
    assert!(r.cursor().playing && r.cursor().t_ns == 0, "from the start again");
    assert!(r.advance(10));
    assert_eq!((r.press("ArrowLeft", false), r.press("ArrowRight", false)), (Pressed::FrameBefore, Pressed::FrameAfter));
    assert!(!r.cursor().playing);
    r.press("l", false);
    assert_eq!((r.range(), r.cursor().loop_range), (vec![0.0, 1_000.0], true));
    for key in ["", "Tab", "é", "x"] {
        assert_eq!(r.press(key, false), Pressed::None, "{key:?}");
    }
}

const AGENT: &str = "client/agent.jsonl";

/// Rows of a client's track with these titles.
fn said(titles: &[&str]) -> String {
    titles.iter().enumerate().map(|(i, title)| format!("{{\"t\":{},\"kind\":\"point\",\"title\":\"{title}\"}}\n", 10 * i + 10)).collect()
}

fn titles(r: &Recording) -> Vec<String> {
    let row = |i| parsed(&r.row("client:agent", i).unwrap().unwrap())["row"]["title"].as_str().unwrap().to_owned();
    let titles: Vec<_> = (0..r.count("client:agent").unwrap()).map(row).collect();
    // The timeline's lane has the same rows, each once.
    let lane = &r.rows().data.clients[0];
    assert_eq!((lane.items.items.iter().map(|i| i.text.clone()).collect::<Vec<_>>(), &lane.note), (titles.clone(), &None));
    titles
}

#[test]
fn a_clients_label_and_color_are_what_a_page_may_show() {
    let client = |name: &str, label: Value, color: Value| json!({"name": name, "label": label, "color": color, "file": format!("client/{name}.jsonl")});
    let mut r = Recording::new(&manifest(|m| {
        m["tracks"]["client"] = json!([
            client("a", json!("  Run\nwith token=abc123def456 "), json!("#A0B0C0")),
            client("b", json!(" "), json!("url(https://example.com/x)")),
            client("c", Value::Null, Value::Null),
        ]);
    }))
    .unwrap();
    r.finish().unwrap();
    let lanes = parsed(&r.lanes());
    let of = |field: &str| lanes.as_array().unwrap().iter().rev().take(3).rev().map(|l| l[field].clone()).collect::<Vec<_>>();
    assert_eq!(of("label"), ["Run with token=[redacted]", "b", "c"]);
    assert_eq!(of("color"), [json!("#a0b0c0"), Value::Null, Value::Null]);
    assert_eq!(of("client"), [0, 1, 2]);
    // As the timeline's lanes are headed.
    let headers: Vec<_> = r.rows().data.clients.iter().map(|c| c.label.clone()).collect();
    assert_eq!(of("label"), headers);
}

#[test]
fn clients_of_one_name_have_lanes_of_their_own() {
    let mut r = Recording::new(&manifest(|m| {
        (m["state"], m["span"]["t1_ns"]) = (json!("complete"), json!(1_000_000_000));
        m["tracks"]["client"] = json!([
            {"name": "a", "file": "client/a.jsonl", "count": 2},
            {"name": "a", "file": "client/b.jsonl", "count": 2},
            {"name": "later", "file": "client/later.jsonl", "count": 1000},
        ]);
    }))
    .unwrap();
    for (path, title) in [("client/a.jsonl", "one"), ("client/b.jsonl", "two")] {
        let i = number(&r, path);
        r.feed(i, 0, format!("{{\"t\":10,\"kind\":\"span\",\"open\":true,\"id\":\"s\",\"title\":\"{title}\"}}\n{{\"t\":5000000010,\"kind\":\"end\",\"id\":\"s\"}}\n").as_bytes()).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    for (name, title) in [("client:a", "one"), ("client:a (2)", "two")] {
        let mut t = crate::timeline::Timeline::new(&r, 100.0);
        let lanes = parsed(&t.lanes(&r));
        let lane = lanes.as_array().unwrap().iter().find(|l| l["name"] == name).unwrap().clone();
        let hit = parsed(&t.hit(&r, 50.0, lane["y"].as_f64().unwrap() as f32 + 2.0).unwrap());
        assert_eq!((&hit["lane"], &hit["row"]), (&json!(name), &json!(0)));
        // The pointer and the page say the same of a span that outlasts the recording.
        assert!(hit["text"].as_str().unwrap().starts_with(title) && hit["text"].as_str().unwrap().ends_with("for 999 ms"), "{hit}");
        let row = parsed(&r.row(name, 0).unwrap().unwrap());
        assert_eq!((&row["summary"], &row["endNs"]), (&json!(title), &json!(1_000_000_000)));
        assert_eq!(row["row"]["d"], 5_000_000_000_u64, "how long it took is in the row");
        t.hide(&[name.to_owned()]).unwrap();
        let left = parsed(&t.lanes(&r));
        let left: Vec<_> =
            left.as_array().unwrap().iter().filter_map(|l| l["name"].as_str()).filter(|n| n.starts_with("client:a")).collect();
        assert!(left.len() == 1 && left[0] != name, "{left:?}");
    }
    assert_eq!(r.rows().data.clients[2].note, None, "it hasn't come yet");
}

#[test]
fn rows_that_an_update_has_yet_to_bring_arent_missing() {
    let counted = |n: u64| manifest(|m| m["tracks"]["client"][0]["count"] = json!(n));
    let note = |r: &Recording| r.rows().data.clients[0].note.clone();
    let mut r = Recording::new(&counted(1)).unwrap();
    let i = number(&r, AGENT);
    r.feed(i, 0, said(&["one"]).as_bytes()).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    // The manifest is ahead of the track, which hasn't come again.
    r.update(&counted(3)).unwrap();
    r.finish().unwrap();
    assert_eq!((titles(&r), note(&r)), (vec!["one".to_owned()], None));
    r.update(&counted(3)).unwrap();
    r.feed(i, 0, said(&["one", "two"]).as_bytes()).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!(note(&r).as_deref(), Some("Can't read 1 of this track's 3 rows"));
}

#[test]
fn a_replaced_track_has_no_row_of_the_old_one() {
    let (mut r, _) = live();
    // Longer than the old one, and begun but not whole at first: nothing of either is mixed.
    let new = said(&["one", "two", "three", "four"]);
    r.update(&manifest(|_| {})).unwrap();
    let i = number(&r, AGENT);
    r.feed(i, 0, &new.as_bytes()[..60]).unwrap();
    r.finish().unwrap();
    assert_eq!(titles(&r), ["tap"], "until all of it is there");
    r.update(&manifest(|_| {})).unwrap();
    r.feed(i, 0, &new.as_bytes()[..60]).unwrap();
    r.feed(i, 60, &new.as_bytes()[60..]).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!(titles(&r), ["one", "two", "three", "four"]);
    // A shorter one, whose first try broke off.
    let new = said(&["five"]);
    r.update(&manifest(|_| {})).unwrap();
    r.feed(i, 0, b"{\"t\":").unwrap();
    r.feed(i, 0, new.as_bytes()).unwrap();
    r.end(i).unwrap();
    assert_eq!(r.feed(i, new.len() as u64, b"x").unwrap_err().kind, "format", "it has ended");
    r.finish().unwrap();
    assert_eq!((titles(&r), r.count("input"), r.count("perf")), (vec!["five".to_owned()], Ok(1), Ok(1)));
    // One that is none any more.
    r.update(&manifest(|_| {})).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!(r.count("client:agent"), Ok(0));
}

#[test]
fn too_many_rows_cost_neither_the_old_ones_nor_another_fetch() {
    let logs = |m: &mut Value| m["tracks"]["logs"] = json!([{"source": "logcat", "file": "logs/logcat.jsonl"}]);
    let mut r = Recording::new(&manifest(logs)).unwrap();
    let row = "{\"t\":7}\n";
    for (path, text) in [("events.jsonl", event(1, "app")), (AGENT, said(&["one"])), ("logs/logcat.jsonl", row.into())] {
        let i = number(&r, path);
        r.feed(i, 0, text.as_bytes()).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    r.update(&manifest(logs)).unwrap();
    let (events, agent, log) = (number(&r, "events.jsonl"), number(&r, AGENT), number(&r, "logs/logcat.jsonl"));
    assert!(events < log && agent < log);
    let text = event(2, "app").repeat(1_000_100);
    r.feed(events, event(1, "app").len() as u64, text.as_bytes()).unwrap();
    r.end(events).unwrap();
    let fault = r.finish().unwrap_err();
    assert_eq!((fault.kind, fault.file.as_deref()), ("limit", Some("events.jsonl")));
    assert_eq!((titles(&r), r.count("logs")), (vec!["one".to_owned()], Ok(1)));
    assert!(r.count("app").unwrap() > 999_000);
    r.update(&manifest(logs)).unwrap();
    assert_eq!(have(&r)[events].1 as usize, event(1, "app").len() + text.len(), "its bytes are there");
    assert_eq!(have(&r)[log].1 as usize, row.len());
}

#[test]
fn recordings_share_the_memory_there_is() {
    static POOL: Pool = Pool::new(10_000);
    let logs = manifest(|m| m["tracks"] = json!({"logs": [{"source": "logcat", "file": "logs/logcat.jsonl"}]}));
    let open = || {
        let mut r = Recording::within(&logs, &POOL).unwrap();
        r.feed(0, 0, &[b' '; 3_000]).unwrap();
        r.feed(0, 3_000, b"\n{\"t\":1}\n").unwrap();
        r.end(0).unwrap();
        r.finish().unwrap();
        r
    };
    let mut kept = vec![open(), open(), open()];
    let mut fourth = Recording::within(&logs, &POOL).unwrap();
    let fault = fourth.feed(0, 0, &[b' '; 3_000]).unwrap_err();
    assert_eq!((fault.kind, fault.file.as_deref()), ("limit", Some("logs/logcat.jsonl")));
    assert_eq!(fourth.room(0, 3_000).unwrap_err().kind, "limit");
    let r = &mut kept[0];
    r.update(&logs).unwrap();
    assert_eq!(r.feed(0, 3_009, &[b' '; 3_000]).unwrap_err().kind, "limit");
    r.end(0).unwrap();
    r.finish().unwrap();
    assert_eq!(r.count("logs"), Ok(1), "what is shown stays");
    kept.pop();
    fourth.feed(0, 0, &[b' '; 3_000]).unwrap();
    // An update that is given up, and one that is done, hold no more than what is shown.
    for i in 0..20 {
        kept[0].update(&logs).unwrap();
        kept[0].end(0).unwrap();
        if i % 2 == 0 {
            kept[0].finish().unwrap();
        }
    }
    drop((kept, fourth));
    assert_eq!(POOL.room(10_000), Ok(()));
}

#[test]
fn the_row_a_key_stepped_to_is_known_and_stays_chosen_while_it_grows() {
    let mut r = Recording::new(&manifest(|m| m["tracks"] = json!({"events": {"file": "events.jsonl"}}))).unwrap();
    let text = [(20, "app"), (20, "input"), (10, "input"), (20, "input"), (20, "marker"), (90, "app")].map(|(t, l)| event(t, l)).concat();
    r.feed(0, 0, text.as_bytes()).unwrap();
    r.finish().unwrap();
    let chosen =
        |r: &Recording| r.chosen().map(|c| parsed(&c)).map(|c| (c["lane"].as_str().unwrap().to_owned(), c["row"].as_u64().unwrap()));
    let at = |lane: &str, row| Some((lane.to_owned(), row));
    let mut steps = Vec::new();
    for _ in 0..5 {
        r.press("ArrowRight", true);
        steps.push(chosen(&r));
    }
    assert_eq!(steps, [at("input", 0), at("input", 1), at("input", 2), at("app", 0), at("app", 1)]);
    r.press("ArrowLeft", true);
    assert_eq!((chosen(&r), r.cursor().t_ns), (at("app", 0), 20));

    // Earlier rows come late, and one at the same time.
    let update = manifest(|m| m["tracks"] = json!({"events": {"file": "events.jsonl"}}));
    r.update(&update).unwrap();
    let more = [(5, "app"), (6, "input"), (20, "input"), (300, "app")].map(|(t, l)| event(t, l)).concat();
    r.feed(0, text.len() as u64, more.as_bytes()).unwrap();
    r.finish().unwrap();
    assert_eq!((chosen(&r), r.cursor().t_ns, r.cursor().duration_ns()), (at("app", 1), 20, 300));
    r.press("ArrowRight", true);
    assert_eq!(chosen(&r), at("app", 2));
    r.seek(20);
    assert_eq!(chosen(&r), None);
    r.seek(0);
    r.press("m", false);
}

#[test]
fn what_a_recording_says_of_its_device() {
    let r = Recording::new(&manifest(|m| {
        m["device"] = json!({"id": "emulator-5554", "name": "Watch", "platform": "android", "form_factor": "watch", "sub_platform": "wearos",
                             "screen": {"width": 454, "height": 454, "scale": 2.0}});
    }));
    let info = parsed(&r.unwrap().info());
    assert_eq!((&info["device"], &info["deviceId"], &info["subPlatform"]), (&json!("Watch"), &json!("emulator-5554"), &json!("wearos")));
    assert_eq!(info["screen"], json!({"width": 454, "height": 454, "scale": 2.0}));
    let (r, _) = live();
    assert_eq!((&parsed(&r.info())["subPlatform"], &parsed(&r.info())["screen"]), (&Value::Null, &Value::Null));
}

#[test]
fn touches_lie_on_the_picture_of_the_display_in_use() {
    let read = |edit: &dyn Fn(&mut Value), rows: &[Value]| {
        let mut r = Recording::new(&manifest(edit)).unwrap();
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let i = number(&r, "events.jsonl");
        r.feed(i, 0, text.as_bytes()).unwrap();
        r.end(i).unwrap();
        r.finish().unwrap();
        r
    };
    let tap = |t: u64, x: u32, y: u32| json!({"t": t, "track": "input", "type": "tap", "src": "api", "args": {"x": x, "y": y}});
    // The video is a tenth of the screens' size, and the outer one is turned in it.
    let folds = |m: &mut Value| {
        m["device"]["displays"] =
            json!([{"name": "outer", "width": 1000, "height": 2000}, {"name": "inner", "width": 3000, "height": 2000}]);
        let picture = |t, d, w, h| json!({"t_ns": t, "display": d, "width": w, "height": h});
        m["video"] = json!({"state": "webm", "codec": "vp9", "width": 300, "height": 200,
            "pictures": [picture(0, "outer", 200, 100), picture(2_000_000_000u64, "inner", 300, 200)]});
    };
    let swipe = json!({"t": 3_000_000_000u64, "track": "input", "type": "swipe", "src": "api",
        "args": {"x1": 0, "y1": 1000, "x2": 3000, "y2": 1000, "duration_ms": 1000}});
    let r = read(&folds, &[tap(1_000_000_000, 500, 500), tap(2_000_000_000, 1500, 500), swipe]);
    assert!(r.touches(999_999_999).is_empty());
    let near = |a: &[f64], b: &[f64]| assert!(a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6), "{a:?} for {b:?}");
    near(&r.touches(1_000_000_000), &[0.25, 0.5, 0.02, 0.04, 1.0, 0.0]);
    near(&r.touches(2_000_000_000), &[0.5, 0.25, 0.02, 0.03, 1.0, 0.0]);
    let half = r.touches(3_500_000_000);
    near(&half[..2], &[0.5, 0.5]);
    assert_eq!((half[5] as usize * 2, half[6]), (half.len() - 6, 0.0), "a trail from where it began");
    assert!(r.touches(4_460_000_000).is_empty(), "it has faded");

    // One screen, whose recording says nothing of its pictures.
    let plain = |m: &mut Value| {
        m["device"]["screen"] = json!({"width": 1080, "height": 1920, "scale": 3.0});
        m["video"] = json!({"state": "webm", "codec": "vp9", "width": 108, "height": 192});
    };
    near(&read(&plain, &[tap(5, 540, 480)]).touches(5)[..2], &[0.5, 0.25]);
    assert!(read(&|_| {}, &[tap(5, 540, 480)]).touches(5).is_empty(), "nothing says how large its screen is");
}
