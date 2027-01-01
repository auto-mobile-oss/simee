#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use sim_recording::timeline::lanes::MAX_WIDTH;

use super::*;

/// Ten seconds with an input at each second, two log lines, a sample and an attachment.
fn recording() -> Recording {
    let m = json!({
        "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d"}, "state": "complete",
        "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 10_000_000_000u64},
        "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
        "tracks": {"events": {"file": "events.jsonl"}, "logs": [{"source": "logcat", "file": "logs/logcat.jsonl"}],
                   "perf": {"file": "perf/samples.jsonl"}},
        "attachments": [{"name": "a\ntrace", "path": "attachments/a", "kind": "perfetto", "t0_ns": 0, "t1_ns": 9_000_000_000u64}]
    });
    let mut r = Recording::new(&serde_json::to_vec(&m).unwrap()).unwrap();
    let events: String =
        (1..10u64).map(|s| format!("{{\"t\":{},\"track\":\"input\",\"type\":\"tap\",\"src\":\"api\"}}\n", s * 1_000_000_000)).collect();
    let files = [
        ("events.jsonl", events.as_str()),
        ("logs/logcat.jsonl", "{\"t\":1000000000,\"lvl\":\"I\"}\n{\"t\":5000000000,\"lvl\":\"E\"}\n"),
        ("perf/samples.jsonl", "{\"t\":1000000000,\"m\":\"mem.footprint\",\"v\":1}\n{\"t\":2000000000,\"m\":\"cpu.pct\",\"v\":5}\n"),
    ];
    let listed: Value = serde_json::from_str(&r.files()).unwrap();
    for (i, file) in listed.as_array().unwrap().iter().enumerate() {
        let text = files.iter().find(|(path, _)| file["path"] == *path).unwrap().1;
        r.feed(i, 0, text.as_bytes()).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    r
}

fn lane(t: &Timeline, r: &Recording, name: &str) -> (f32, f32) {
    let lanes: Value = serde_json::from_str(&t.lanes(r)).unwrap();
    let lane = lanes.as_array().unwrap().iter().find(|l| l["name"] == name).unwrap().clone();
    (lane["y"].as_f64().unwrap() as f32, lane["height"].as_f64().unwrap() as f32)
}

/// How many shapes of each kind a drawing has; it must end where a shape does.
fn kinds(numbers: &[f32], texts: usize) -> [usize; 5] {
    let mut out = [0; 5];
    let mut at = 0;
    while at < numbers.len() {
        let kind = numbers[at] as usize;
        if kind == 4 {
            assert_eq!(numbers[at + 7] as usize, out[4]);
        }
        out[kind] += 1;
        at += pack::STRIDE + if kind == 3 { numbers[at + 2] as usize * 2 } else { 0 };
    }
    assert_eq!((at, out[4]), (numbers.len(), texts));
    out
}

#[test]
fn a_drawing_is_shapes_and_their_texts() {
    let r = recording();
    let mut t = Timeline::new(&r, 1_000.0);
    t.set_theme(r#"{"names":true,"ruler":24}"#).unwrap();
    let numbers = t.draw(&r);
    let texts: Vec<_> = t.texts().split('\n').map(str::to_owned).collect();
    let [_, lines, dots, _, _] = kinds(&numbers, texts.len());
    assert!(lines > 10 && dots >= 9);
    assert_eq!(texts.iter().filter(|t| *t == "a trace").count(), 1, "a line break in a name is a space");
    assert_eq!(t.draw(&r), numbers);
    assert_eq!(lane(&t, &r, "video").0, 24.0);
    let (y, h) = lane(&t, &r, "marker");
    assert_eq!(t.height(&r), y + h);
}

#[test]
fn what_moves_is_a_drawing_of_its_own() {
    let mut r = recording();
    let mut t = Timeline::new(&r, 1_000.0);
    assert_eq!(kinds(&t.draw_over(&r, None), 0), [0, 1, 1, 0, 0], "the playhead");
    r.select_range(0, 5);
    r.select_range(1_000_000_000, 2_000_000_000);
    assert_eq!(kinds(&t.draw_over(&r, Some(10.0)), 0), [1, 2, 1, 0, 0]);
    for x in [f32::NAN, f32::INFINITY, -1.0, 1_001.0] {
        assert_eq!(kinds(&t.draw_over(&r, Some(x)), 0), [1, 1, 1, 0, 0], "no pointer at {x}");
    }
}

#[test]
fn a_point_names_the_row_under_it() {
    let r = recording();
    let t = Timeline::new(&r, 1_000.0);
    let at = |name: &str, x: f32, down: f32| {
        let (y, h) = lane(&t, &r, name);
        serde_json::from_str::<Value>(&t.hit(&r, x, y + h * down).unwrap()).unwrap()
    };
    let input = at("input", 302.0, 0.5);
    assert_eq!((&input["lane"], &input["row"], &input["tNs"]), (&json!("input"), &json!(2), &json!(3_000_000_000u64)));
    assert_eq!(at("input", 350.0, 0.5)["row"], Value::Null);
    assert_eq!((&at("logs", 501.0, 0.5)["row"], &at("logs", 700.0, 0.5)["row"]), (&json!(1), &Value::Null));
    // The third of four metrics is the lane's second row by time.
    assert_eq!(at("perf", 100.0, 0.6)["row"], 1);
    assert_eq!(at("attachments", 400.0, 0.5)["row"], 0);
    assert_eq!((t.hit(&r, 5.0, 2.0), t.hit(&r, 5.0, 1e9), t.hit(&r, 5.0, f32::NAN)), (None, None, None));
}

#[test]
fn a_row_has_the_place_it_is_drawn_in() {
    let mut r = recording();
    let mut t = Timeline::new(&r, 1_000.0);
    let place = |t: &Timeline, r: &Recording, name: &str, row| t.place_of(r, name, row).unwrap();
    let (y, h) = lane(&t, &r, "input");
    assert_eq!(place(&t, &r, "input", 2), [300.0, 300.0, y, h]);
    let (y, h) = lane(&t, &r, "attachments");
    assert_eq!(place(&t, &r, "attachments", 0), [0.0, 900.0, y, h]);
    // mem.footprint and cpu.pct are the fourth and the third of four.
    let (y, h) = lane(&t, &r, "perf");
    assert_eq!(place(&t, &r, "perf", 0), [100.0, 100.0, y + h * 0.75, h / 4.0]);
    assert_eq!(place(&t, &r, "perf", 1)[2..], [y + h * 0.5, h / 4.0]);
    for (name, row) in [("input", 99), ("state", 0), ("video", 0)] {
        assert_eq!(place(&t, &r, name, row), [0.0; 0], "{name}");
    }
    assert_eq!(t.place_of(&r, "nope", 0).unwrap_err().kind, "missing");
    t.view_mut().show_range(5_000_000_000, 6_000_000_000);
    assert!(place(&t, &r, "input", 0)[0] < 0.0 && place(&t, &r, "input", 8)[0] > 1_000.0, "off screen");
    t.hide(&["input".into()]).unwrap();
    assert!(place(&t, &r, "input", 2).is_empty());

    // Three requests at once are in a row each, where the pointer finds them.
    let m = json!({
        "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d"}, "state": "complete",
        "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 1_000},
        "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
        "tracks": {"network": {"file": "network/flows.jsonl"}}, "attachments": []
    });
    r = Recording::new(&serde_json::to_vec(&m).unwrap()).unwrap();
    let flow = |t: u64| format!("{{\"t\":{t},\"end\":900,\"method\":\"GET\",\"url\":\"http://a/{t}\",\"status\":200}}\n");
    r.feed(0, 0, [100, 200, 300].map(flow).concat().as_bytes()).unwrap();
    r.finish().unwrap();
    assert_eq!(r.count("network"), Ok(3));
    t = Timeline::new(&r, 1_000.0);
    let (y, h) = lane(&t, &r, "network");
    for row in 0..3 {
        let p = place(&t, &r, "network", row);
        assert_eq!(p, [100.0 * (row + 1) as f32, 900.0, y + h / 3.0 * row as f32, h / 3.0]);
        let hit: Value = serde_json::from_str(&t.hit(&r, 500.0, p[2] + p[3] / 2.0).unwrap()).unwrap();
        assert_eq!(hit["row"], row);
    }
}

#[test]
fn sizes_and_lanes_that_are_none_are_refused() {
    let r = recording();
    let mut t = Timeline::new(&r, 1_000.0);
    let before = t.lanes(&r);
    for sizes in ["", "[]x", "{\"ruler\":-1}", "{\"gap\":257}", "{\"bar\":1.5}", "{\"dot\":1e99}", "{\"rular\":1}"] {
        assert_eq!(t.set_theme(sizes).unwrap_err().kind, "format", "{sizes}");
    }
    assert_eq!(t.hide(&["logs".into(), "nope".into()]).unwrap_err().kind, "missing");
    assert_eq!(t.lanes(&r), before);
    t.hide(&["logs".into(), "video".into()]).unwrap();
    assert!(!t.lanes(&r).contains("logs") && t.height(&r) > 0.0);
    t.hide(&[]).unwrap();
    assert_eq!(t.lanes(&r), before);
}

#[test]
fn any_view_a_page_asks_for_is_bounded() {
    let mut r = recording();
    let mut t = Timeline::new(&r, f32::INFINITY);
    assert_eq!(t.view().width(), MAX_WIDTH);
    let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -5.0, 1e30, 100.0];
    for a in odd {
        for b in odd {
            t.view_mut().set_width(a);
            t.view_mut().wheel(a, b, a);
            t.view_mut().zoom(f64::from(a), b);
            t.press(a, b, false);
            t.hit(&r, a, b);
            assert!(t.view().t0() < t.view().t1() && t.view().t1() <= 10_000_000_000, "{a} {b}");
            assert!(t.draw(&r).len() < 2_000_000);
        }
    }
    // It grows: all of it stays all of it.
    t.view_mut().fit();
    r.reach(20_000_000_000);
    t.resize(&r);
    assert!(t.view().is_whole() && t.view().t1() == 20_000_000_000);
    t.view_mut().show_range(1_000_000_000, 2_000_000_000);
    let span = (t.view().t0(), t.view().t1());
    r.reach(u64::MAX);
    t.resize(&r);
    assert_eq!((t.view().t0(), t.view().t1()), span);
    assert!(t.reveal(u64::MAX) && !t.reveal(u64::MAX));
    t.draw(&r);
}

/// Two tracks of clients: an agent's with a nested call, a message and a failure, and one without a color.
fn with_clients(state: &str, clients: &[(&str, &str)]) -> Recording {
    let tracks: Vec<_> = clients
        .iter()
        .map(|(name, _)| json!({"name": name, "label": format!("The {name}"), "color": "#336699", "file": format!("client/{name}.jsonl")}))
        .collect();
    let mut r = Recording::new(&client_manifest(state, &tracks)).unwrap();
    for (i, (_, text)) in clients.iter().enumerate() {
        r.feed(i, 0, text.as_bytes()).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    r
}

fn client_manifest(state: &str, tracks: &[Value]) -> Vec<u8> {
    let m = json!({
        "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d"}, "state": state,
        "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 1_000},
        "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
        "tracks": {"client": tracks}, "attachments": []
    });
    serde_json::to_vec(&m).unwrap()
}

const AGENT: &str = r#"{"t":100,"kind":"span","id":"run","open":true,"title":"Run"}
{"t":200,"kind":"call","d":300,"title":"tap","ok":false,"error":"token=abc123def456"}
{"t":600,"kind":"text","role":"user","body":"Hello"}
{"t":900,"kind":"end","id":"run"}
"#;
const STEPS: &str = "{\"t\":400,\"kind\":\"point\",\"title\":\"step\"}\nnot a row\n";

#[test]
fn a_clients_lane_is_drawn_hit_and_found_as_the_others_are() {
    let r = with_clients("complete", &[("agent", AGENT), ("steps", STEPS)]);
    let mut t = Timeline::new(&r, 1_000.0);
    let lanes: Value = serde_json::from_str(&t.lanes(&r)).unwrap();
    let last: Vec<_> = lanes.as_array().unwrap().iter().rev().take(2).rev().map(|l| (l["name"].clone(), l["label"].clone())).collect();
    assert_eq!(last, [("client:agent".into(), "The agent".into()), ("client:steps".into(), "The steps".into())]);

    // Each row where the pointer finds it, and what it says without the secret.
    let mut said = Vec::new();
    for (name, rows) in [("client:agent", 3), ("client:steps", 1)] {
        let (y, h) = lane(&t, &r, name);
        assert_eq!(r.count(name), Ok(rows));
        for row in 0..rows {
            let [x0, x1, top, height] = t.place_of(&r, name, row).unwrap()[..] else { panic!("{name} {row}") };
            assert!(x1 >= x0 && top >= y && top + height <= y + h + 0.01);
            let hit: Value = serde_json::from_str(&t.hit(&r, (x0 + x1) / 2.0, top + height / 2.0).unwrap()).unwrap();
            assert_eq!((&hit["lane"], &hit["row"]), (&json!(name), &json!(row)));
            said.push((x0, x1, (top - y) / height, hit["text"].as_str().unwrap().split(" · 0:").next().unwrap().to_owned()));
        }
    }
    let want = [
        (100.0, 900.0, 1.0, "Run"),
        (200.0, 500.0, 2.0, "tap · failed: token=[redacted]"),
        (600.0, 600.0, 0.0, "user: Hello"),
        (400.0, 400.0, 0.0, "step"),
    ];
    assert_eq!(said, want.map(|(a, b, row, text)| (a, b, row, text.to_owned())));
    assert!(t.place_of(&r, "client:agent", 3).unwrap().is_empty());
    let (y, h) = lane(&t, &r, "client:steps");
    let note: Value = serde_json::from_str(&t.hit(&r, 5.0, y + h - 1.0).unwrap()).unwrap();
    assert_eq!((&note["text"], &note["row"]), (&json!("Can't read 1 of this track's 2 rows"), &Value::Null));

    // The roles say whose color a shape has.
    let numbers = t.draw(&r);
    assert!(t.texts().contains("Can't read 1 of this track's 2 rows") && !t.texts().contains("abc123"));
    let roles = pack::roles();
    let (mut at, mut seen) = (0, Vec::new());
    while at < numbers.len() {
        let role = roles[numbers[at + 1] as usize];
        if role.track == Some("client") {
            seen.push((role.role, role.client.unwrap(), role.tone.unwrap()));
        }
        at += pack::STRIDE + if numbers[at] == 3.0 { numbers[at + 2] as usize * 2 } else { 0 };
    }
    seen.sort_unstable();
    assert_eq!(seen, [("bar", 0, "failed"), ("bar", 0, "plain"), ("dot", 0, "plain"), ("dot", 1, "plain")]);
}

#[test]
fn a_hidden_clients_lane_stays_hidden_when_its_track_comes_later() {
    let mut r = with_clients("recording", &[("agent", AGENT)]);
    let mut t = Timeline::new(&r, 1_000.0);
    let names = |t: &Timeline, r: &Recording| -> Vec<String> {
        let lanes: Value = serde_json::from_str(&t.lanes(r)).unwrap();
        lanes.as_array().unwrap().iter().filter_map(|l| l["name"].as_str()?.strip_prefix("client:").map(str::to_owned)).collect()
    };
    t.hide(&["logs".into(), "client:steps".into()]).unwrap();
    assert_eq!(names(&t, &r), ["agent"]);
    let tracks = ["agent", "steps", "more"].map(|name| json!({"name": name, "file": format!("client/{name}.jsonl")}));
    r.update(&client_manifest("recording", &tracks)).unwrap();
    for (i, text) in [(1, STEPS), (2, STEPS)] {
        r.feed(i, 0, text.as_bytes()).unwrap();
        r.end(i).unwrap();
    }
    r.finish().unwrap();
    assert_eq!(names(&t, &r), ["agent", "more"]);
    assert!(t.place_of(&r, "client:steps", 0).unwrap().is_empty() && !t.place_of(&r, "client:more", 0).unwrap().is_empty());
    t.hide(&["client:agent".into()]).unwrap();
    assert_eq!(names(&t, &r), ["steps", "more"]);
    // The old rows of a file that didn't come again are there once.
    assert_eq!(r.rows().data.clients[0].items.items.len(), 3);
}

#[test]
fn more_clients_than_are_drawn_are_lanes_of_rows_alone() {
    let names: Vec<_> = (0..20).map(|i| format!("c{i}")).collect();
    let r = with_clients("complete", &names.iter().map(|n| (n.as_str(), AGENT)).collect::<Vec<_>>());
    let mut t = Timeline::new(&r, 1_000.0);
    let known = pack::roles().len() as f32;
    let numbers = t.draw(&r);
    let mut at = 0;
    while at < numbers.len() {
        assert!(numbers[at + 1] < known);
        at += pack::STRIDE + if numbers[at] == 3.0 { numbers[at + 2] as usize * 2 } else { 0 };
    }
    assert!(!t.place_of(&r, "client:c15", 0).unwrap().is_empty() && t.place_of(&r, "client:c16", 0).unwrap().is_empty());
    assert_eq!(r.count("client:c19"), Ok(3));
}
