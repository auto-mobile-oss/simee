//! A mock backend's rooms, broadcasts and actors: AutoMobile's timelines (`testdata/prototype-mock/actors.json`)
//! and the unit cases of its `prototypeMockRooms.test.ts`, `PrototypeMockActors.test.ts` and
//! `PrototypeMockBackend.test.ts`.

use serde_json::{Value, json};
use simee_prototype::mock::{Delivery, MAX_MOCK_ACTOR_PENDING, MAX_MOCK_ROOM_MEMBERS, MemberId, check_definition};
use std::collections::BTreeMap;

use crate::mock::{Engine, backend, call, request};

fn join(engine: &mut Engine, target: &str) -> MemberId {
    let asked = request("GET", target, None);
    engine.join(&asked.path, asked.query).expect("joined")
}

fn frames(engine: &mut Engine, who: MemberId) -> Vec<String> {
    let Delivery { frames, closed } = engine.take(who);
    assert_eq!(closed, None);
    frames
}

/// The frames `who` got, read as JSON: the order of an object's keys is the build's.
fn json_frames(engine: &mut Engine, who: MemberId) -> Vec<Value> {
    frames(engine, who).iter().map(|frame| serde_json::from_str(frame).expect("JSON")).collect()
}

/// The room frames a backend saw: room, who from, data.
fn seen(engine: &Engine) -> Vec<Value> {
    let log = engine.request_log(0).into_iter().map(|entry| entry.to_json());
    log.filter(|entry| entry.get("room").is_some()).map(|entry| json!([entry["room"], entry["from"], entry["data"]])).collect()
}

#[test]
fn every_actor_timeline_goes_as_it_says() {
    let fixture: Value = serde_json::from_str(include_str!("../../testdata/prototype-mock/actors.json")).expect("present");
    let cases = fixture["cases"].as_array().expect("present");
    assert_eq!(cases.len(), 5);
    for case in cases {
        let (mut engine, mut now) = (backend(&case["definition"]), 0);
        for (at, step) in case["steps"].as_array().expect("present").iter().enumerate() {
            let at = format!("{}, step {at}", case["name"]);
            if let Some(asked) = step.get("request") {
                let text = |key: &str| asked[key].as_str().expect("present");
                let (status, _) = call(&mut engine, text("method"), text("path"), asked.get("body").cloned());
                assert_eq!(json!(status), step["status"], "{at}");
            }
            if let Some(ms) = step["advanceMs"].as_u64() {
                now += ms;
                engine.advance(now);
            }
            for (name, items) in step["expect"].as_object().into_iter().flatten() {
                assert_eq!(&json!(engine.snapshot()[name]), items, "{at}: {name}");
            }
        }
    }
}

#[test]
fn a_connection_is_greeted_with_params_and_query_bound() {
    let mut engine = backend(&json!({"rooms": [
        {"path": "/rooms/:roomId", "onConnect": [{"type": "welcome", "room": "{params.roomId}", "me": "{query.user}"}, 1]},
    ]}));
    let who = join(&mut engine, "/rooms/general?user=ana");
    assert_eq!(json_frames(&mut engine, who), [json!({"type": "welcome", "room": "general", "me": "ana"}), json!(1)]);
    assert!(frames(&mut engine, who).is_empty(), "once");
    let refused = engine.join("/feed", BTreeMap::new()).expect_err("no such room");
    assert_eq!((refused.status, refused.message.as_str()), (404, "No mock room matches /feed."));
    assert_eq!(engine.room_count(), 1);
}

#[test]
fn a_send_is_echoed_relayed_or_only_kept() {
    let mut engine = backend(&json!({"rooms": [
        {"path": "/rooms/:roomId", "relay": true}, {"path": "/echo", "echo": true}, {"path": "/quiet"},
    ]}));
    let [a, b, other, echo, quiet] = ["/rooms/x", "/rooms/x", "/rooms/y", "/echo", "/quiet"].map(|at| join(&mut engine, at));
    for (from, text) in [(a, "hello"), (echo, "ping"), (quiet, "x")] {
        assert!(engine.send(from, text));
    }
    let got = [a, b, other, echo, quiet].map(|who| frames(&mut engine, who));
    assert_eq!(got, [vec![], vec!["hello".to_owned()], vec![], vec!["ping".to_owned()], vec![]]);
    assert_eq!(
        seen(&engine),
        [json!(["/rooms/x", "client", "hello"]), json!(["/echo", "client", "ping"]), json!(["/quiet", "client", "x"])]
    );
    engine.leave(b);
    assert!(engine.send(a, "alone") && !engine.send(b, "gone"));
    assert!(frames(&mut engine, b).is_empty());
}

#[test]
fn a_timeline_runs_for_each_connection_until_it_leaves() {
    let mut engine = backend(&json!({"rooms": [{"path": "/drivers/:id", "timeline": [
        {"afterMs": 3000, "frame": {"lat": 2}}, {"afterMs": 1000, "frame": {"lat": 1, "driver": "{params.id}"}},
    ]}]}));
    let first = join(&mut engine, "/drivers/7");
    engine.advance(1000);
    let second = join(&mut engine, "/drivers/7");
    assert_eq!(json_frames(&mut engine, first), [json!({"lat": 1, "driver": "7"})]);
    engine.leave(first);
    engine.advance(3000);
    assert_eq!(json_frames(&mut engine, second), [json!({"lat": 1, "driver": "7"})]);
    engine.advance(4000);
    assert_eq!(frames(&mut engine, second), [r#"{"lat":2}"#]);
}

#[test]
fn a_publish_reaches_the_room_a_path_names_however_it_is_written() {
    let mut engine = backend(&json!({"rooms": [{"path": "/rooms/:roomId"}]}));
    let [short, space, query, hash] = ["/rooms/a", "/rooms/a%20b", "/rooms/a%3Fb", "/rooms/a%23b"].map(|at| join(&mut engine, at));
    for (room, frame, reached) in
        [("/rooms/a b", json!({"n": 1}), 1), ("/rooms/a?b", json!("q"), 1), ("/rooms/a#b", json!(null), 1), ("/rooms/empty", json!("x"), 0)]
    {
        assert_eq!(engine.publish(room, &frame), Some(reached), "{room}");
    }
    let got = [short, space, query, hash].map(|who| frames(&mut engine, who).concat());
    assert_eq!(got, ["", r#"{"n":1}"#, "q", "null"]);
    assert_eq!(seen(&engine)[0], json!(["/rooms/a%20b", "publish", "{\"n\":1}"]));
}

#[test]
fn frames_and_rooms_are_bounded() {
    let mut engine = backend(&json!({"rooms": [{"path": "/r", "relay": true}]}));
    let who = join(&mut engine, "/r");
    let big = "x".repeat(simee_prototype::host::max_frame_bytes() + 1);
    assert!(!engine.send(who, &big));
    assert_eq!(engine.publish("/r", &json!(big)), None);
    assert!(seen(&engine).is_empty());
    for _ in 1..MAX_MOCK_ROOM_MEMBERS {
        join(&mut engine, "/r");
    }
    assert_eq!(engine.join("/r", BTreeMap::new()).expect_err("full").status, 503);
}

#[test]
fn a_backend_that_ends_closes_its_connections_and_writes_no_more() {
    let mut engine = backend(&json!({
        "collections": {"ticks": []}, "rooms": [{"path": "/r", "timeline": [{"afterMs": 5, "frame": 1}]}],
        "actors": [{"every": 100, "maxRuns": 50, "do": [{"append": "ticks", "value": {"n": 1}}]}],
    }));
    let who = join(&mut engine, "/r");
    engine.advance(100);
    engine.end("gone");
    engine.end("again");
    engine.advance(1000);
    assert_eq!(engine.take(who), Delivery { frames: vec!["1".into()], closed: Some((1001, "gone".into())) });
    assert!(!engine.send(who, "x") && engine.join("/r", BTreeMap::new()).is_err());
    assert_eq!(engine.snapshot()["ticks"].len(), 1);
}

fn chat(messages: &Value, extra: Value) -> Engine {
    let mut definition = json!({
        "collections": {"messages": messages}, "rooms": [{"path": "/rooms/:roomId", "relay": true}],
        "broadcasts": {"messages": {"room": "/rooms/{item:/roomId}", "frame": {"type": "message", "message": "{item}"}}},
    });
    for (key, part) in extra.as_object().cloned().unwrap_or_default() {
        definition[key] = part;
    }
    backend(&definition)
}

#[test]
fn a_created_item_is_broadcast_to_the_room_it_names() {
    let mut engine = chat(&json!([]), json!({}));
    let [general, other] = ["/rooms/general", "/rooms/other"].map(|at| join(&mut engine, at));
    let (status, item) = call(&mut engine, "POST", "/messages", Some(json!({"roomId": "general", "text": "hi"})));
    assert_eq!(status, 201);
    let got: Vec<Value> = frames(&mut engine, general).iter().map(|f| serde_json::from_str(f).expect("JSON")).collect();
    assert_eq!(got, [json!({"type": "message", "message": item})]);
    assert!(frames(&mut engine, other).is_empty());
    let log = engine.request_log(0);
    assert_eq!((log[0].to_json()["method"].clone(), log[1].to_json()["from"].clone()), (json!("POST"), json!("broadcast")));
}

#[test]
fn only_a_stored_write_of_a_named_method_is_broadcast() {
    let held = json!([{"id": 1, "roomId": "general"}]);
    let mut engine = chat(&held, json!({"faults": [{"path": "/messages", "method": "POST", "status": 500, "every": 1}]}));
    let general = join(&mut engine, "/rooms/general");
    call(&mut engine, "POST", "/messages", Some(json!({"roomId": "general"})));
    call(&mut engine, "PATCH", "/messages/1", Some(json!({"text": "x"})));
    call(&mut engine, "DELETE", "/messages/1", None);
    assert!(frames(&mut engine, general).is_empty());

    let canned = json!({"routes": [{"method": "POST", "path": "/messages", "status": 201, "body": {"roomId": "general"}}]});
    let mut engine = chat(&json!([]), canned);
    let general = join(&mut engine, "/rooms/general");
    call(&mut engine, "POST", "/messages", Some(json!({"roomId": "general"})));
    assert!(frames(&mut engine, general).is_empty() && engine.snapshot()["messages"].is_empty());

    let on_patch = json!({
        "routes": [{"method": "GET", "path": "/literal", "body": "{item}"}],
        "broadcasts": {"messages": {"room": "/rooms/{item:/roomId}", "frame": "{item:/text}", "on": ["PATCH"]}},
    });
    let mut engine = chat(&held, on_patch);
    let general = join(&mut engine, "/rooms/general");
    call(&mut engine, "PATCH", "/messages/1", Some(json!({"text": "edited"})));
    assert_eq!(frames(&mut engine, general), ["edited"]);
    assert_eq!(call(&mut engine, "GET", "/literal", None).1, json!("{item}"), "bound in a broadcast only");
}

#[test]
fn a_broadcast_to_an_odd_room_leaves_the_write_as_it_was() {
    let mut engine = chat(&json!([]), json!({"broadcasts": {"messages": {"room": "/{item:/roomId}", "frame": "{item}"}}}));
    assert_eq!(call(&mut engine, "POST", "/messages", Some(json!({"roomId": "/x"}))).0, 201);
    assert_eq!(seen(&engine)[0][0], "//x");
    assert_eq!(engine.snapshot()["messages"].len(), 1);
}

#[test]
fn a_full_schedule_drops_runs_and_keeps_the_cadence() {
    let mut engine = backend(&json!({"collections": {"log": [], "ticks": []}, "actors": [
        {"on": {"route": "GET /log"}, "afterMs": 1000, "do": [{"append": "log", "value": {}}]},
        {"every": 100, "maxRuns": 15, "do": [{"afterMs": 1, "append": "ticks", "value": {}}]},
    ]}));
    for _ in 0..300 {
        call(&mut engine, "GET", "/log", None);
    }
    engine.advance(2000);
    assert_eq!(engine.snapshot()["log"].len(), MAX_MOCK_ACTOR_PENDING);
    // Nine runs came while the schedule was full; the tenth is due after the backlog.
    assert_eq!(engine.snapshot()["ticks"].len(), 6);
    assert_eq!(engine.actor_count(), 2);
}

#[test]
fn a_definition_check_names_what_is_wrong_with_rooms_broadcasts_and_actors() {
    let ticking = |step: Value| json!({"collections": {"a": []}, "actors": [{"every": 100, "maxRuns": 1, "do": [step]}]});
    let wait = json!([{"afterMs": 1}]);
    for (definition, path, message) in [
        (ticking(json!({"publish": {"channel": "room:1"}})), "actors[0].do[0].publish", "publish is not supported"),
        (ticking(json!({"append": "nope", "value": {}})), "actors[0].do[0]", "no collection named \"nope\""),
        (ticking(json!({"update": "a", "value": {}})), "actors[0].do[0].id", "id goes with update or remove"),
        (ticking(json!({"append": "a"})), "actors[0].do[0].value", "value goes with append or update"),
        (ticking(json!({"remove": "a", "id": ""})), "actors[0].do[0].id", "id is 1 to 256 characters"),
        (ticking(json!({"append": "a", "remove": "a", "id": 1, "value": {}})), "actors[0].do[0]", "at most one of append"),
        (ticking(json!({})), "actors[0].do[0]", "a step needs append"),
        (json!({"actors": [{"every": 100, "do": wait}]}), "actors[0]", "every needs maxRuns"),
        (json!({"actors": [{"every": 99, "maxRuns": 1, "do": wait}]}), "actors[0].every", "from 100 to 600000"),
        (
            json!({"actors": [{"on": {"route": "GET /a"}, "every": 100, "maxRuns": 1, "do": wait}]}),
            "actors[0]",
            "exactly one of on or every",
        ),
        (json!({"actors": [{"do": wait}]}), "actors[0]", "exactly one of on or every"),
        (json!({"actors": [{"on": {"route": "/a"}, "do": wait}]}), "actors[0].on.route", "route must look like \"POST /feed/:id\""),
        (json!({"actors": [{"on": {"route": "GET /a"}, "do": []}]}), "actors[0].do", "at least one step"),
        (json!({"actors": vec![json!({"on": {"route": "GET /a"}, "do": wait}); 17]}), "actors", "at most 16 actors"),
        (json!({"rooms": [{"path": "rooms"}]}), "rooms[0].path", "path must look like /rooms/:roomId"),
        (json!({"rooms": [{"path": "/r", "echo": 1}]}), "rooms[0].echo", "echo must be true or false"),
        (json!({"rooms": [{"path": "/r", "timeline": [{"frame": 1}]}]}), "rooms[0].timeline[0].afterMs", "afterMs is required"),
        (json!({"rooms": [{"path": "/r", "timeline": [{"afterMs": 1}]}]}), "rooms[0].timeline[0].frame", "a frame is required"),
        (json!({"rooms": [{"path": "/r", "onConnect": vec![0; 65]}]}), "rooms[0].onConnect", "at most 64 onConnect"),
        (json!({"broadcasts": {"a": {"room": "/r", "frame": 1}}}), "broadcasts", "must name a collection"),
        (json!({"collections": {"a": []}, "broadcasts": {"a": {"room": "r", "frame": 1}}}), "broadcasts.a.room", "room must be a path"),
        (
            json!({"collections": {"a": []}, "broadcasts": {"a": {"room": "/r", "frame": 1, "on": ["GET"]}}}),
            "broadcasts.a.on",
            "one or more of",
        ),
    ] {
        let error = check_definition(&definition).expect_err("refused");
        assert_eq!(error.path, path, "{definition}");
        assert!(error.message.contains(message), "{definition}: {}", error.message);
    }
    let frame = "x".repeat(700 * 1024);
    let over = json!({"collections": {"a": [{"id": 1, "t": frame}]}, "rooms": [{"path": "/r", "onConnect": [frame]}]});
    assert_eq!(check_definition(&over).expect_err("refused").path, "", "rooms count against the size of a backend");
}
