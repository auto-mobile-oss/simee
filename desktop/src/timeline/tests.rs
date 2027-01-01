use rune::{Cx, Env, Runtime};
use serde_json::{Value, json};
use sim_recording::timeline::client as lanes_client;
use sim_recording::timeline::lanes::{self, RULER_H};
use sim_recording::timeline::{Anchor, Cursor, Track};

use super::*;

const S: u64 = 1_000_000_000;

/// A window with a timeline and nothing else: the host the hooks reach.
struct Host {
    tl: Timeline,
    cursor: Cursor,
    hidden: Vec<Track>,
    opened: Vec<String>,
}

fn at(h: &mut Host) -> Option<(&mut Timeline, &mut Cursor)> {
    Some((&mut h.tl, &mut h.cursor))
}

fn hide(h: &mut Host, track: Track, on: bool) {
    h.hidden.retain(|t| *t != track);
    if on {
        h.hidden.push(track);
    }
}

fn open(h: &mut Host, record: &str) {
    h.opened.push(record.to_owned());
}

const HOOKS: Hooks<Host> = Hooks { at, hide, open };

fn host_view(h: &Host, _: &mut Cx<Host>) -> El {
    col().px(16.0).py(16.0).child(view(&h.tl, &h.cursor, &h.hidden, tok::theme(true), true, HOOKS))
}

fn window() -> Runtime<Host> {
    let (duration, data) = fixture();
    let host =
        Host { tl: Timeline::new("r1", duration, data, 600.0), cursor: Cursor::new(duration), hidden: Vec::new(), opened: Vec::new() };
    let mut rt = Runtime::new(host, host_view, (1000.0, 600.0), Env::new(true, 2.0));
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<Host>) {
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
}

fn rect(rt: &Runtime<Host>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key} is on screen")).rect
}

/// The window point of time `t` in the middle of `track`'s lane (or the ruler with `None`).
fn point(rt: &Runtime<Host>, t: u64, track: Option<Track>) -> (f32, f32) {
    let [x, y, ..] = rect(rt, LANES_KEY);
    let tl = &rt.state.tl;
    let ly = match track {
        Some(track) => {
            let lane = laid_out(&rt.state.tl, &rt.state.hidden).into_iter().find(|l| l.track == track).unwrap();
            RULER_H + lane.y + lane.h / 2.0
        }
        None => RULER_H / 2.0,
    };
    (x + tl.view.x_of(t), y + ly)
}

#[test]
fn the_lanes_fill_the_width_beside_their_names() {
    let rt = window();
    let [_, _, w, h] = rect(&rt, LANES_KEY);
    assert_eq!(rt.state.tl.view.width(), w, "the view is as wide as the lanes are laid out");
    assert!(w > 800.0 && w < 1000.0 - LABEL_W, "{w}");
    assert_eq!(h, RULER_H + laid_out(&rt.state.tl, &[]).last().map(|l| l.y + l.h).unwrap());
    for track in Track::ALL {
        let shown = track != Track::Signposts;
        assert_eq!(rt.find(&label_key(track)).is_some(), shown, "{track:?} has its name, signposts only with a collection");
    }
}

#[test]
fn a_signpost_collection_has_a_lane_and_its_intervals_a_tooltip() {
    let mut rt = window();
    let before = rect(&rt, LANES_KEY)[3];
    let mut data = (*rt.state.tl.data).clone();
    let row = |t: u64, end: Option<u64>, name: &str| Signpost {
        t: t as i64,
        end: end.map(|e| e as i64),
        open: false,
        pid: 7,
        name: name.into(),
        category: "com.acme:net".into(),
    };
    data.push_signpost(&row(20 * S, Some(30 * S), "fetch"));
    data.push_signpost(&row(40 * S, None, "tick"));
    data.finish();
    rt.update(|h, _| {
        h.tl.data = std::sync::Arc::new(data);
        h.tl.generation += 1;
    });
    settle(&mut rt);
    assert!(rt.find(&label_key(Track::Signposts)).is_some());
    assert_eq!(rect(&rt, LANES_KEY)[3], before + lanes::height(Track::Signposts) + GAP);
    // The lane's first of three rows holds both.
    let layout = laid_out(&rt.state.tl, &[]);
    let lane = layout.iter().find(|l| l.track == Track::Signposts).unwrap();
    let text = |t: u64| hover_at(&rt.state.tl, &layout, rt.state.tl.view.x_of(t), RULER_H + lane.y + 2.0).unwrap().hit.text;
    let (fetch, tick) = (text(25 * S), text(40 * S));
    assert!(fetch.starts_with("fetch · com.acme:net · ") && fetch.ends_with(" for 10.0 s"), "{fetch}");
    assert!(tick.starts_with("tick · com.acme:net · "), "{tick}");
}

#[test]
fn a_click_on_a_lane_seeks_and_clears_the_anchor() {
    let mut rt = window();
    rt.state.cursor.seek_row(Track::Logs, &[S], 0);
    assert_eq!(rt.state.cursor.anchor, Some(Anchor { track: Track::Logs, line: 0 }));
    let (x, y) = point(&rt, 30 * S, Some(Track::Logs));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    let t = rt.state.cursor.t_ns;
    assert!(t.abs_diff(30 * S) < 100_000_000, "{t}");
    assert_eq!(rt.state.cursor.anchor, None);
    assert_eq!(rt.state.cursor.range, None, "a click selects nothing");
}

#[test]
fn a_drag_on_a_lane_selects_a_range_and_the_ruler_scrubs() {
    let mut rt = window();
    let (x0, y) = point(&rt, 10 * S, Some(Track::Network));
    let (x1, _) = point(&rt, 20 * S, Some(Track::Network));
    rt.pointer_down(x0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x0 + 10.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x1, y);
    rt.frame(1.0 / 60.0);
    let (a, b) = rt.state.cursor.range.expect("selecting while it moves");
    assert!(a.abs_diff(10 * S) < 100_000_000 && b.abs_diff(20 * S) < 100_000_000, "{a} {b}");
    rt.pointer_up(x1, y);
    settle(&mut rt);
    assert!(rt.state.cursor.range.is_some());
    assert_eq!(rt.state.cursor.t_ns, 0, "a range doesn't move the cursor");
    let (r0, ry) = point(&rt, 5 * S, None);
    let (r1, _) = point(&rt, 40 * S, None);
    rt.pointer_down(r0, ry);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.cursor.t_ns.abs_diff(5 * S) < 100_000_000);
    rt.pointer_move(r1, ry);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.cursor.t_ns.abs_diff(40 * S) < 100_000_000, "the ruler scrubs while it moves");
    rt.pointer_up(r1, ry);
    settle(&mut rt);
    assert!(rt.state.cursor.range.is_some(), "scrubbing keeps the range");
}

#[test]
fn hovering_an_item_names_it_in_a_tooltip() {
    let mut rt = window();
    assert!(rt.find(HOVER_KEY).is_none());
    let (x, y) = point(&rt, 47 * S, Some(Track::App));
    rt.pointer_move(x, y);
    settle(&mut rt);
    let hover = rt.state.tl.hover.clone().expect("hovering");
    assert!(hover.hit.text.starts_with("crash bundle=com.example.shop"), "{}", hover.hit.text);
    assert!(rt.find(HOVER_KEY).is_some());
    let (x, y) = point(&rt, 45 * S, Some(Track::Attachments));
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(rt.state.tl.hover.as_ref().unwrap().hit.text.contains("checkout.perfetto-trace"));
}

#[test]
fn the_wheel_zooms_about_the_pointer_and_fit_shows_it_all() {
    let mut rt = window();
    assert!(rt.find(FIT_KEY).is_none(), "the whole recording is shown");
    let (x, y) = point(&rt, 30 * S, Some(Track::Logs));
    rt.wheel_xy(x, y, 0.0, lanes::WHEEL_POINTS as f32);
    settle(&mut rt);
    let v = rt.state.tl.view;
    assert_eq!(v.span(), 30 * S);
    assert!(v.t0() > 0 && v.t_at(x - rect(&rt, LANES_KEY)[0]).abs_diff(30 * S) < 100_000_000, "{v:?}");
    let (fx, fy) = rt.find(FIT_KEY).expect("zoomed in, Fit shows");
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    settle(&mut rt);
    assert!(rt.state.tl.view.is_whole());
}

#[test]
fn pressing_a_lane_name_hides_it_and_its_chip_shows_it_again() {
    let mut rt = window();
    let (x, y) = rt.find(&label_key(Track::Perf)).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.hidden, [Track::Perf]);
    assert!(rt.find(&label_key(Track::Perf)).is_none());
    let h = rect(&rt, LANES_KEY)[3];
    assert_eq!(h, RULER_H + laid_out(&rt.state.tl, &[Track::Perf]).last().map(|l| l.y + l.h).unwrap());
    let (x, y) = rt.find(&hidden_key(Track::Perf)).expect("its chip");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert!(rt.state.hidden.is_empty());
    assert!(rt.find(&hidden_key(Track::Perf)).is_none());
}

#[test]
fn a_double_click_on_an_attachment_opens_its_perf_record() {
    let mut rt = window();
    let (x, y) = point(&rt, 45 * S, Some(Track::Attachments));
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    settle(&mut rt);
    assert_eq!(rt.state.opened, ["r-checkout"]);
    let (x, y) = point(&rt, 20 * S, Some(Track::Attachments));
    rt.frame(1.0);
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    settle(&mut rt);
    assert_eq!(rt.state.opened.len(), 1, "no attachment there");
}

/// `recording` and `recording_events` as the API answers them, logs in pages of two.
fn fake(calls: &mut Vec<Value>, method: &str, p: &Value) -> Result<Value, String> {
    calls.push(json!({"method": method, "p": p}));
    let rows = |track: &str| -> Vec<Value> {
        match track {
            "events" => vec![json!({"t": 5, "track": "input", "type": "tap", "src": "api", "args": {}})],
            "logs" => {
                (0..5).map(|i| json!({"t": i * 10, "lvl": if i == 3 { "E" } else { "I" }, "tag": "x", "pid": 1, "msg": "m"})).collect()
            }
            "network" => vec![json!({"t": 10, "end": 20, "method": "GET", "url": "u", "status": 404})],
            "perf" => vec![json!({"t": 0, "m": "cpu.pct", "v": 12.0})],
            "signposts" => vec![json!({"t": 30, "end": 45, "pid": 7, "name": "fetch", "category": "com.acme:net"})],
            _ => Vec::new(),
        }
    };
    match method {
        "recording" => {
            use sim_recording::recording::manifest::{
                Attachment, Clock, Device, EventsTrack, LogTrack, NetworkTrack, Origin, PerfTrack, Span,
            };
            let device = Device { id: "d".into(), ..Default::default() };
            let mut m = Manifest::new("r1".into(), device, Origin::default(), Clock::start("CLOCK_MONOTONIC", 0, 0));
            m.span = Span { t0_ns: 0, t1_ns: 100, ..Default::default() };
            m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count: 1, ..Default::default() });
            m.tracks.logs = vec![LogTrack { source: "logcat".into(), file: "logs/logcat.jsonl".into(), ..Default::default() }];
            m.tracks.network = Some(NetworkTrack { file: "network/flows.jsonl".into(), ..Default::default() });
            m.tracks.perf = Some(PerfTrack { file: "perf/samples.jsonl".into(), metrics: vec!["cpu.pct".into()], ..Default::default() });
            m.attachments = vec![Attachment {
                name: "a.trace".into(),
                path: "attachments/a.trace".into(),
                kind: "perfetto".into(),
                t0_ns: 10,
                t1_ns: 50,
                record_id: Some("r9".into()),
                extra: [("source".to_owned(), json!("signposts"))].into_iter().collect(),
            }];
            serde_json::to_value(m).map_err(|e| e.to_string())
        }
        "recording_events" => {
            let all = rows(p["track"].as_str().unwrap());
            if p["track"] == "logs" {
                let from: usize = p["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
                let next = (from + 2 < all.len()).then(|| (from + 2).to_string());
                Ok(json!({"rows": all[from..(from + 2).min(all.len())], "next_cursor": next}))
            } else {
                Ok(json!({"rows": all, "next_cursor": null}))
            }
        }
        m => Err(format!("unexpected {m}")),
    }
}

#[test]
fn read_pages_every_track_into_the_lanes() {
    let mut calls = Vec::new();
    let Tracks { manifest, data, missing } = read(&mut |m: &str, p: &Value| fake(&mut calls, m, p), |_| Ok(None), "r1").unwrap();
    assert_eq!(missing, None);
    assert_eq!(manifest.span.t1_ns, 100);
    assert_eq!((data.input.len(), data.logs.len(), data.log_errors, data.flows.len()), (1, 5, vec![30], 1));
    assert_eq!(data.perf["cpu.pct"], [(0, 12.0)]);
    assert_eq!((data.signposts.items[0].t, data.signposts.items[0].end), (30, 45));
    assert_eq!(calls[0], json!({"method": "recording", "p": {"id": "r1", "reveal": true}}), "with its attachments");
    assert_eq!(data.attachments[0].record_id.as_deref(), Some("r9"));
    let logs: Vec<_> = calls.iter().filter(|c| c["p"]["track"] == "logs").map(|c| c["p"].clone()).collect();
    assert_eq!(logs.len(), 3, "three pages of two");
    assert!(logs.iter().all(|p| p["source"] == "logcat" && p["limit"] == 1000));
    assert_eq!(logs[2]["cursor"], "4");
}

/// The recording of [`fake`] with the tracks of an agent and of a test (#6296), whose file is gone.
fn fake_clients(calls: &mut Vec<Value>, m: &str, p: &Value) -> Result<Value, String> {
    if m == "recording_events" && p["track"] == "client" {
        calls.push(p.clone());
        return match p["source"].as_str() {
            Some("agent") => Ok(json!({"rows": [
                {"t": 10, "kind": "span", "id": "run", "open": true, "title": "Buy a ticket"},
                {"t": 20, "kind": "call", "id": "c1", "d": 30, "title": "tap", "ok": false, "error": "404"},
                {"t": 60, "kind": "text", "role": "assistant", "body": "It failed"},
            ], "next_cursor": null})),
            _ => Err("the recording has no client track\nmore".into()),
        };
    }
    let mut out = fake(&mut Vec::new(), m, p)?;
    if m == "recording" {
        out["state"] = json!("complete");
        out["tracks"]["client"] = json!([
            {"name": "agent", "label": "Shopping agent", "color": "#3366ff", "file": "client/agent.jsonl", "count": 3},
            {"name": "steps", "file": "client/steps.jsonl", "count": 2},
        ]);
    }
    Ok(out)
}

/// #6296: a client's track has a lane in its color, whose rows the pointer names and which can be hidden.
#[test]
fn a_clients_track_is_a_lane_in_its_color() {
    let mut calls = Vec::new();
    let Tracks { data, missing, .. } = read(&mut |m: &str, p: &Value| fake_clients(&mut calls, m, p), |_| Ok(None), "r1").unwrap();
    assert_eq!((missing, calls.len()), (None, 2));
    let (agent, steps) = (Track::Client(0), Track::Client(1));
    let mut rt = window();
    rt.update(|h, _| h.tl = Timeline::new("r2", 100, data, h.tl.view.width()));
    settle(&mut rt);
    let label =
        |rt: &Runtime<Host>, track| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&label_key(track))).and_then(|e| e.text);
    assert_eq!((label(&rt, agent).as_deref(), label(&rt, steps).as_deref()), (Some("Shopping agent"), Some("steps")));
    let data = rt.state.tl.data.clone();
    assert_eq!(own_color(&data, agent), Color::srgb_u8(0x33, 0x66, 0xff));
    assert_eq!(own_color(&data, steps), lane_color(steps), "one without a color has the timeline's");
    let t = tok::theme(true);
    assert_eq!(color(Role::Dot(agent, Tone::Plain), &data, t), own_color(&data, agent));
    assert_eq!(color(Role::Dot(agent, Tone::Failed), &data, t), tone_color(Tone::Failed), "a failure stands out in it");
    // What can't be read is said in its lane.
    let said = |rt: &Runtime<Host>, what: &str| rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains(what)));
    assert!(said(&rt, "Can't read this track: the recording has no client track"));

    // The lane's rows: the message, the span to the end, the call in it.
    let lane = laid_out(&rt.state.tl, &[]).into_iter().find(|l| l.track == agent).unwrap();
    let [x, y, ..] = rect(&rt, LANES_KEY);
    for (time, row, want) in [(60, 0.5, "assistant: It failed"), (90, 1.5, "Buy a ticket"), (30, 2.5, "tap · failed: 404")] {
        rt.pointer_move(x + rt.state.tl.view.x_of(time), y + RULER_H + lane.y + row * lanes_client::ROW_H);
        settle(&mut rt);
        let hover = rt.state.tl.hover.clone().expect("hovering");
        assert!(hover.hit.text.starts_with(want) && matches!(hover.hit.target, Target::Row(t, _) if t == agent), "{hover:?}");
        assert!(said(&rt, want), "in the tooltip");
    }

    let before = rect(&rt, LANES_KEY)[3];
    let (hx, hy) = rt.find(&label_key(agent)).unwrap();
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    settle(&mut rt);
    assert_eq!(rt.state.hidden, [agent]);
    assert_eq!(rect(&rt, LANES_KEY)[3], before - lane.h - GAP);
    assert!(rt.find(&label_key(agent)).is_none() && rt.find(&label_key(steps)).is_some());
    let (cx, cy) = rt.find(&hidden_key(agent)).expect("its chip");
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    assert!(rt.find(&label_key(agent)).is_some());
}

/// A manifest from elsewhere may name two tracks alike, and the rows of a name are the first one's.
#[test]
fn a_track_of_another_ones_name_says_so() {
    let mut calls = Vec::new();
    let mut call = |m: &str, p: &Value| {
        let mut out = fake_clients(&mut calls, m, p)?;
        if m == "recording" {
            out["tracks"]["client"][1]["name"] = json!("agent");
        }
        Ok(out)
    };
    let Tracks { data, .. } = read(&mut call, |_| Ok(None), "r1").unwrap();
    assert_eq!(calls.len(), 1, "it is asked for once");
    assert_eq!(data.clients.iter().map(|c| c.items.len()).collect::<Vec<_>>(), [3, 0]);
    assert_eq!(data.clients[1].note.as_deref(), Some("Can't read this track: another track has its name"));
    assert_ne!(data.lane_name(Track::Client(0)), data.lane_name(Track::Client(1)));
}

/// A hidden client's lane is kept by its track's name: in another recording it may be at another place.
#[test]
fn a_hidden_clients_lane_is_kept_by_name() {
    use crate::registry::testing::{settle, window};
    let of = |names: &[&str]| {
        let mut m = Manifest::new("r".into(), Default::default(), Default::default(), sim_recording::recording::Clock::start("x", 0, 0));
        m.tracks.client = names
            .iter()
            .map(|n| sim_recording::recording::ClientTrack { name: (*n).into(), file: format!("client/{n}.jsonl"), ..Default::default() })
            .collect();
        let mut data = Data::default();
        data.set_clients(&m);
        data.finish();
        data
    };
    let mut rt = window(super::scene);
    rt.update(|s, _| {
        let tl = s.player.shown_mut().and_then(|p| p.timeline.as_mut()).expect("a timeline");
        tl.data = Arc::new(of(&["agent", "steps"]));
        tl.changed();
    });
    settle(&mut rt);
    let (x, y) = rt.find(&label_key(Track::Client(1))).expect("the lane's name");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.prefs.current.tool_layout.timeline_hidden, ["client:steps"]);
    assert!(rt.find(&label_key(Track::Client(1))).is_none() && rt.find(&hidden_key(Track::Client(1))).is_some());
    let prefs = &rt.state.prefs.current.tool_layout;
    assert_eq!(prefs.hidden_lanes(&of(&["steps", "agent"])), [Track::Client(0)]);
    assert_eq!(prefs.hidden_lanes(&of(&["agent"])), []);
}

/// #6293: the device lane has the hinge's movements and the screen's changes, as the web player's.
#[test]
fn the_device_lane_has_the_hinge_and_the_screens() {
    let states = |_: &Manifest| {
        let rows = r#"{"t":0,"angle":0.0,"display":"outer","posture":"closed","screen":"on"}
{"t":20,"angle":0.0,"display":"outer","moving":true,"posture":"closed","screen":"on"}
{"t":60,"angle":180.0,"display":"inner","posture":"open","screen":"on"}
{"t":80,"angle":180.0,"display":"inner","posture":"open","screen":"off"}"#;
        Ok(Some(DeviceStates::parse(rows.as_bytes())))
    };
    let api = &mut |m: &str, p: &Value| fake(&mut Vec::new(), m, p);
    let Tracks { data, missing, .. } = read(api, states, "r1").unwrap();
    assert_eq!(missing, None);
    let rows: Vec<_> = data.device.items.iter().map(|i| (i.t, i.end, i.text.as_str())).collect();
    assert_eq!(rows, [(20, 60, "hinge 0° → 180°, open"), (60, 60, "inner screen shows"), (80, 80, "screen off")]);
    // They are drawn: a bar and dots.
    let mut tl = Timeline::new("r1", 100, data, 600.0);
    let bars = |tl: &Timeline| {
        let mut list = List::default();
        list.draw(&tl.view, &tl.data, &laid_out(tl, &[]), &theme());
        list.shapes.iter().filter(|s| matches!(s.role(), Role::Bar(Track::Device, _) | Role::Dot(Track::Device, _))).count()
    };
    assert_eq!(bars(&tl), 3);
    // One that can't be read leaves the other lanes, and the status line says so.
    let Tracks { data, missing, .. } = read(api, |_| Err("device_state.jsonl: gone\nmore".into()), "r1").unwrap();
    assert_eq!(missing.as_deref(), Some("Can't read the device's states: device_state.jsonl: gone"));
    assert_eq!((data.device.len(), data.input.len()), (0, 1));
    tl.data = Arc::new(data);
    assert_eq!(bars(&tl), 0);
}

/// #6293: a device-state file with damaged lines is read as far as it goes, and the timeline says what is missing.
#[test]
fn damaged_lines_of_the_device_states_are_counted() {
    fn api(m: &str, p: &Value) -> Result<Value, String> {
        let mut out = fake(&mut Vec::new(), m, p)?;
        if m == "recording" {
            out["tracks"]["device_state"] = json!({"file": "device_state.jsonl", "count": 3});
        }
        Ok(out)
    }
    fn some(_: &Manifest) -> Result<Option<DeviceStates>, String> {
        Ok(Some(DeviceStates::parse(b"{\"t\":0,\"screen\":\"on\"}\nbroken\n{\"t\":9,\"screen\":\"off\"}")))
    }
    fn all(_: &Manifest) -> Result<Option<DeviceStates>, String> {
        Ok(Some(DeviceStates::parse(b"{\"t\":0}\n{\"t\":1}\n{\"t\":2}\n{\"t\":3}")))
    }
    let read = |states: States| read(&mut |m: &str, p: &Value| api(m, p), states, "r1");
    let tracks = read(some).unwrap();
    assert_eq!(
        (tracks.missing.as_deref(), tracks.data.device.len()),
        (Some("Can't read the device's states: 2 of 3 rows are readable"), 1)
    );
    assert_eq!(read(all).unwrap().missing, None, "a recording that goes on has more than its manifest says");

    // The status line keeps saying it once the tracks are there.
    let mut tl = Timeline::new("r1", 1, Data::default(), 600.0);
    *tl.loaded.lock().unwrap() = Some(read(some));
    assert!(tl.poll());
    assert!(tl.status.as_deref().is_some_and(|s| s.starts_with("Can't read the device's states")));
    assert_eq!((tl.data.device.len(), tl.data.input.len()), (1, 1));
}

/// Playing and hovering redraw what lies over the lanes, never the lanes.
#[test]
fn a_moving_playhead_or_pointer_doesnt_draw_the_lanes_again() {
    let mut rt = window();
    let drawn = || DRAWN.with(std::cell::Cell::get);
    let before = drawn();
    assert!(before > 0);
    let (x, y) = point(&rt, 10 * S, Some(Track::Logs));
    for i in 0..30u8 {
        rt.update(|h, _| h.cursor.seek(u64::from(i) * S));
        rt.pointer_move(x + f32::from(i), y);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(drawn(), before);
    rt.update(|h, _| {
        h.tl.view.zoom(2.0, 100.0);
        h.tl.changed();
    });
    rt.frame(1.0 / 60.0);
    assert!(drawn() > before, "another span does");
}

#[test]
fn a_read_whose_cursor_doesnt_move_ends() {
    let mut n = 0;
    let mut call = |m: &str, p: &Value| -> Result<Value, String> {
        n += 1;
        assert!(n < 50, "stuck");
        match m {
            "recording" => fake(&mut Vec::new(), m, p),
            _ => Ok(json!({"rows": [], "next_cursor": "same"})),
        }
    };
    assert!(read(&mut call, |_| Ok(None), "r1").is_ok());
}

#[test]
fn a_timeline_opened_on_a_thread_takes_its_data_at_the_next_poll() {
    fn api(_: &mut Session, m: &str, p: &Value) -> Result<Value, String> {
        fake(&mut Vec::new(), m, p)
    }
    fn broken(_: &mut Session, _: &str, _: &Value) -> Result<Value, String> {
        Err("no such recording\nmore".into())
    }
    let mut tl = Timeline::open("r1", 1, api, None);
    assert!(tl.status.is_some());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !tl.poll() {
        assert!(std::time::Instant::now() < deadline, "read");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!((tl.status.clone(), tl.data.logs.len(), tl.view.duration_ns()), (None, 5, 100));
    let mut bad = Timeline::open("r1", 1, broken, None);
    while !bad.poll() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(bad.status.as_deref(), Some("Can't read the recording's tracks: no such recording"));
}

/// The main window: the `timeline` scene's lanes move the playing recording's session cursor.
#[test]
fn in_the_window_the_lanes_move_the_playback_sessions_cursor() {
    use crate::registry::testing::{info, settle, window};
    let mut rt = window(super::scene);
    let [x, y, ..] = info(&rt, LANES_KEY).expect("the timeline is under the transport").rect;
    let p = rt.state.player.shown().unwrap();
    assert_eq!(p.cursor.t_ns, 47 * S);
    let (tl, cursor_range) = (p.timeline.as_ref().unwrap(), p.cursor.range);
    let lane = lanes::layout(&[], GAP).into_iter().find(|l| l.track == Track::Logs).unwrap();
    let (cx, cy) = (x + tl.view.x_of(10 * S), y + RULER_H + lane.y + lane.h / 2.0);
    assert!(cursor_range.is_some());
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    let t = rt.state.player.shown().unwrap().cursor.t_ns;
    assert!(t.abs_diff(10 * S) < 200_000_000, "{t}");
    assert_eq!(
        info(&rt, "playback-time").and_then(|e| e.text).as_deref().map(|s| s.starts_with("0:10")),
        Some(true),
        "the transport reads the same cursor"
    );
    // Hiding a lane keeps it in the settings.
    let (hx, hy) = rt.find(&label_key(Track::Video)).unwrap();
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    settle(&mut rt);
    assert_eq!(rt.state.prefs.current.tool_layout.hidden_lanes(&Data::default()), [Track::Video]);
    assert!(rt.find(&hidden_key(Track::Video)).is_some());
}
