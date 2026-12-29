//! The mock backend engine against AutoMobile's request corpus (`testdata/prototype-mock/`) and
//! the unit cases of its `PrototypeMockBackend.test.ts`, with fixed `Random` and `Ids`.

use serde_json::{Value, json};
use simee_prototype::mock::{
    Ids, MockBackend, MockDeps, MockError, MockRequest, MockResponse, Random, Seeded, Seen, check_definition, is_backend_id, target,
};
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};

/// Yields the given draws in order, then repeats the last.
struct Fixed(Vec<f64>, usize);

impl Random for Fixed {
    fn next(&mut self) -> f64 {
        let at = self.1.min(self.0.len() - 1);
        self.1 += 1;
        self.0[at]
    }
}

struct FakeIds(u32);

impl Ids for FakeIds {
    fn next(&mut self) -> String {
        self.0 += 1;
        format!("fake-{}", self.0)
    }
}

/// A backend, and every wait it asked for.
pub(crate) struct Engine {
    backend: MockBackend,
    waits: Vec<u64>,
}

impl Deref for Engine {
    type Target = MockBackend;
    fn deref(&self) -> &MockBackend {
        &self.backend
    }
}

impl DerefMut for Engine {
    fn deref_mut(&mut self) -> &mut MockBackend {
        &mut self.backend
    }
}

impl Engine {
    fn answer(&mut self, request: &MockRequest) -> Result<MockResponse, MockError> {
        let latency = self.backend.latency();
        let chosen = self.backend.choose(request);
        self.waits.extend([latency, chosen.delay_ms].into_iter().filter(|ms| *ms > 0));
        self.backend.finish(request, &chosen)
    }
}

fn backend_with(definition: &Value, draws: Vec<f64>) -> Engine {
    let definition = check_definition(definition).expect("definition");
    let deps = MockDeps { random: Box::new(Fixed(draws, 0)), ids: Box::new(FakeIds(0)) };
    Engine { backend: MockBackend::new(definition, deps), waits: Vec::new() }
}

pub(crate) fn backend(definition: &Value) -> Engine {
    backend_with(definition, vec![0.0])
}

pub(crate) fn request(method: &str, target: &str, body: Option<Value>) -> MockRequest {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    MockRequest { method: method.to_owned(), path: path.to_owned(), query, body }
}

pub(crate) fn call(engine: &mut Engine, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    let response = engine.answer(&request(method, target, body)).expect("answered");
    (response.status, response.body)
}

#[test]
fn every_fixture_case_answers_as_it_says() {
    let fixture: Value = serde_json::from_str(include_str!("../../testdata/prototype-mock/requests.json")).expect("present");
    let cases = fixture["cases"].as_array().expect("present");
    assert_eq!(cases.len(), 7);
    for case in cases {
        let name = case["name"].as_str().expect("present");
        let mut engine = backend(&case["definition"]);
        for step in case["steps"].as_array().expect("present") {
            let (method, target) = (step["method"].as_str().expect("present"), step["path"].as_str().expect("present"));
            let at = format!("{name}: {method} {target}");
            let response = engine.answer(&request(method, target, step.get("body").cloned())).expect("answered");
            assert_eq!(u64::from(response.status), step["status"].as_u64().expect("present"), "{at}");
            if let Some(expect) = step.get("expect") {
                assert_eq!(&response.body, expect, "{at}");
            }
            for (header, value) in step.get("headers").and_then(Value::as_object).into_iter().flatten() {
                assert_eq!(response.headers.get(header).map(String::as_str), value.as_str(), "{at}: {header}");
            }
        }
    }
}

#[test]
fn a_definition_is_copied_so_a_later_write_does_not_change_the_callers_data() {
    let definition = json!({"collections": {"posts": [{"id": 1, "n": 1}]}});
    let mut engine = backend(&definition);
    call(&mut engine, "PATCH", "/posts/1", Some(json!({"n": 2})));
    assert_eq!(definition["collections"]["posts"], json!([{"id": 1, "n": 1}]));
    assert_eq!(engine.snapshot()["posts"], vec![json!({"id": 1, "n": 2})]);
}

#[test]
fn latency_draws_from_random_and_is_waited_for() {
    let definition = json!({"latencyMs": {"min": 100, "max": 200}, "routes": [{"method": "GET", "path": "/x"}]});
    let mut engine = backend_with(&definition, vec![0.0, 0.5, 0.999]);
    for _ in 0..3 {
        call(&mut engine, "GET", "/x", None);
    }
    // min + floor(draw * 101)
    assert_eq!(engine.waits, [100, 150, 200]);
}

#[test]
fn no_latency_means_no_wait_and_neither_does_a_zero_draw() {
    let mut none = backend(&json!({"routes": [{"method": "GET", "path": "/x"}]}));
    call(&mut none, "GET", "/x", None);
    let mut zero = backend(&json!({"latencyMs": {"min": 0, "max": 0}, "routes": [{"method": "GET", "path": "/x"}]}));
    call(&mut zero, "GET", "/x", None);
    assert!(none.waits.is_empty() && zero.waits.is_empty());
}

#[test]
fn a_route_delay_is_waited_for_too() {
    let mut engine = backend(&json!({"routes": [{"method": "GET", "path": "/slow", "delayMs": 250}]}));
    call(&mut engine, "GET", "/slow", None);
    assert_eq!(engine.waits, [250]);
}

#[test]
fn rate_faults_fire_below_the_rate_and_replay_for_the_same_draws() {
    let definition = json!({"routes": [{"method": "GET", "path": "/x"}], "faults": [{"path": "/x", "status": 500, "rate": 0.5}]});
    let run = || {
        let mut engine = backend_with(&definition, vec![0.1, 0.9, 0.49, 0.5]);
        (0..4).map(|_| call(&mut engine, "GET", "/x", None).0).collect::<Vec<_>>()
    };
    assert_eq!(run(), vec![500, 200, 500, 200]);
    assert_eq!(run(), run());
}

#[test]
fn a_fault_matches_by_method_and_path_pattern_only() {
    let mut engine = backend(&json!({
        "routes": [{"method": "GET", "path": "/a/:id"}, {"method": "POST", "path": "/a/:id"}],
        "faults": [{"path": "/a/:id", "method": "POST", "status": 502, "every": 1}],
    }));
    let get = call(&mut engine, "GET", "/a/1", None).0;
    let post = call(&mut engine, "POST", "/a/1", None).0;
    assert_eq!([get, post], [200, 502]);
}

#[test]
fn the_request_log_records_each_answered_request_with_a_sequence_number() {
    let mut engine = backend(&json!({"collections": {"posts": [{"id": 1}]}}));
    call(&mut engine, "get", "/posts?a=b", None);
    call(&mut engine, "POST", "/posts", Some(json!({"x": 1})));
    let log: Vec<Value> = engine.request_log(0).iter().map(|entry| entry.to_json()).collect();
    assert_eq!(
        log,
        [
            json!({"seq": 1, "method": "GET", "path": "/posts", "query": {"a": "b"}, "status": 200}),
            json!({"seq": 2, "method": "POST", "path": "/posts", "query": {}, "status": 201, "body": {"x": 1}}),
        ]
    );
    assert!(matches!(engine.request_log(1)[0].what, Seen::Request { status: 201, .. }));
    assert_eq!(engine.request_log(1).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2]);
}

#[test]
fn the_request_log_keeps_only_the_latest_200_entries() {
    let mut engine = backend(&json!({"routes": [{"method": "GET", "path": "/x"}]}));
    for _ in 0..205 {
        call(&mut engine, "GET", "/x", None);
    }
    let log = engine.request_log(0);
    assert_eq!((log.len(), log[0].seq, log[199].seq), (200, 6, 205));
}

#[test]
fn a_write_over_the_collection_size_budget_is_refused_and_leaves_it_unchanged() {
    let mut engine = backend(&json!({"collections": {"blobs": []}}));
    let big = json!({"text": "x".repeat(600 * 1024)});
    assert_eq!(call(&mut engine, "POST", "/blobs", Some(big.clone())).0, 201);
    assert_eq!(call(&mut engine, "POST", "/blobs", Some(big)).0, 413);
    assert_eq!(engine.snapshot()["blobs"].len(), 1);
}

#[test]
fn ids_and_collection_names_are_compared_percent_decoded() {
    let mut engine = backend(&json!({"collections": {"my-items": [{"id": "a b", "n": 1}, {"id": "€", "n": 2}]}}));
    assert_eq!(call(&mut engine, "GET", "/my-items/a%20b", None).1, json!({"id": "a b", "n": 1}));
    assert_eq!(call(&mut engine, "GET", "/my-items/%E2%82%AC", None).1, json!({"id": "€", "n": 2}));
    assert_eq!(call(&mut engine, "PATCH", "/my-items/a%20b", Some(json!({"n": 9}))).0, 200);
    assert_eq!(call(&mut engine, "DELETE", "/my-items/%E2%82%AC", None).0, 200);
    assert_eq!(engine.snapshot()["my-items"], vec![json!({"id": "a b", "n": 9})]);
    assert_eq!(call(&mut engine, "GET", "/my%2Ditems", None).0, 200);
}

#[test]
fn the_size_budget_covers_every_collection_and_the_canned_routes_together() {
    let big = json!({"text": "x".repeat(600 * 1024)});
    let mut two = backend(&json!({"collections": {"a": [], "b": []}}));
    assert_eq!(call(&mut two, "POST", "/a", Some(big.clone())).0, 201);
    assert_eq!(call(&mut two, "POST", "/b", Some(big.clone())).0, 413);
    assert!(two.snapshot()["b"].is_empty());

    let mut with_route = backend(&json!({
        "collections": {"a": []},
        "routes": [{"method": "GET", "path": "/r", "body": "y".repeat(700 * 1024)}],
    }));
    assert_eq!(call(&mut with_route, "POST", "/a", Some(big)).0, 413);
    assert_eq!(call(&mut with_route, "POST", "/a", Some(json!({"text": "x".repeat(200 * 1024)}))).0, 201);
}

#[test]
fn routes_win_over_collections_and_fall_through_on_method() {
    let mut engine = backend(&json!({
        "collections": {"posts": [{"id": 1}]},
        "routes": [{"method": "GET", "path": "/posts", "status": 503, "body": {"down": true}}],
    }));
    assert_eq!(call(&mut engine, "GET", "/posts", None), (503, json!({"down": true})));
    assert_eq!(call(&mut engine, "GET", "/posts/1", None).0, 200);
    assert_eq!(call(&mut engine, "POST", "/posts", Some(json!({}))).0, 201);
}

#[test]
fn a_binding_that_expands_past_the_response_cap_fails_the_request() {
    let mut engine = backend(&json!({"routes": [{"method": "GET", "path": "/x", "body": ["{query.q}", "{query.q}", "{query.q}"]}]}));
    let long = "z".repeat(100_000);
    let error = engine.answer(&request("GET", &format!("/x?q={long}"), None)).expect_err("refused");
    assert_eq!(error, MockError::ResponseTooLarge { limit: 262_144 });
    assert!(engine.request_log(0).is_empty());
    assert_eq!(call(&mut engine, "GET", "/x?q=a", None).1, json!(["a", "a", "a"]));
}

#[test]
fn sort_is_stable_and_missing_fields_sort_first() {
    let mut engine = backend(&json!({"collections": {"p": [{"id": 1, "k": 2}, {"id": 2}, {"id": 3, "k": 2}, {"id": 4, "k": 1}]}}));
    let ids = |body: Value| body.as_array().expect("present").iter().map(|item| item["id"].as_i64().expect("present")).collect::<Vec<_>>();
    assert_eq!(ids(call(&mut engine, "GET", "/p?_sort=k", None).1), vec![2, 4, 1, 3]);
    assert_eq!(ids(call(&mut engine, "GET", "/p?_sort=-k", None).1), vec![1, 3, 4, 2]);
}

#[test]
fn created_ids_come_from_the_injected_generator() {
    let mut engine = backend(&json!({"collections": {"p": []}}));
    assert_eq!(call(&mut engine, "POST", "/p", Some(json!({"a": 1}))).1, json!({"a": 1, "id": "fake-1"}));
    assert_eq!(call(&mut engine, "POST", "/p", Some(json!({"a": 2}))).1, json!({"a": 2, "id": "fake-2"}));
}

#[test]
fn a_definition_check_names_the_path_of_what_it_refuses() {
    let refused = |definition: Value| {
        let error = check_definition(&definition).expect_err("refused");
        (error.path, error.message)
    };
    let pair = |path: &str, message: &str| (path.to_owned(), message.to_owned());
    assert_eq!(refused(json!({"nope": 1})), pair("nope", "unknown key"));
    assert_eq!(refused(json!({"collections": {"1x": []}})).0, "collections");
    assert_eq!(refused(json!({"collections": {"a": [{"id": ".."}]}})).0, "collections.a[0]");
    assert_eq!(
        refused(json!({"collections": {"a": [{"id": 1}, {"id": "1"}]}})),
        pair("collections.a", "item ids must be unique within a collection")
    );
    assert_eq!(refused(json!({"routes": [{"method": "GET", "path": "feed"}]})).0, "routes[0].path");
    assert_eq!(refused(json!({"routes": [{"method": "GET", "path": "/a", "extra": 1}]})).0, "routes[0].extra");
    assert_eq!(refused(json!({"routes": [{"method": "GET", "path": "/a", "delayMs": 10001}]})).0, "routes[0].delayMs");
    assert_eq!(
        refused(json!({"faults": [{"path": "/a", "status": 500}]})),
        pair("faults[0]", "a fault takes exactly one of every or rate")
    );
    assert_eq!(refused(json!({"faults": [{"path": "/a", "status": 399, "every": 1}]})).0, "faults[0].status");
    assert_eq!(refused(json!({"latencyMs": {"min": 5, "max": 4}})), pair("latencyMs", "latencyMs.min cannot exceed max"));
    assert_eq!(refused(json!({"seed": 4_294_967_296_u64})).0, "seed");
}

#[test]
fn a_definition_check_enforces_the_caps() {
    let routes: Vec<Value> = (0..65).map(|_| json!({"method": "GET", "path": "/a"})).collect();
    assert_eq!(check_definition(&json!({"routes": routes})).expect_err("refused").path, "routes");
    let faults: Vec<Value> = (0..17).map(|_| json!({"path": "/a", "status": 500, "every": 1})).collect();
    assert_eq!(check_definition(&json!({"faults": faults})).expect_err("refused").path, "faults");
    let collections: BTreeMap<String, Value> = (0..17).map(|n| (format!("c{n}"), json!([]))).collect();
    assert_eq!(check_definition(&json!({"collections": collections})).expect_err("refused").path, "collections");
    let items: Vec<Value> = (0..2001).map(|n| json!({"id": n})).collect();
    assert_eq!(check_definition(&json!({"collections": {"a": items}})).expect_err("refused").path, "collections.a");
    let deep = json!({"id": 1, "a": {"b": {"c": {"d": {"e": {"f": {"g": {"h": {"i": 1}}}}}}}}});
    let at_limit = json!({"id": 1, "a": {"b": {"c": {"d": {"e": {"f": {"g": {"h": 1}}}}}}}});
    assert!(check_definition(&json!({"collections": {"a": [at_limit]}})).is_ok());
    assert_eq!(check_definition(&json!({"collections": {"a": [deep]}})).expect_err("refused").path, "collections.a[0]");
    let big = "x".repeat(300 * 1024);
    let over = json!({"collections": {"a": [{"id": 1, "t": big}, {"id": 2, "t": big}, {"id": 3, "t": big}, {"id": 4, "t": big}]}});
    assert_eq!(check_definition(&over).expect_err("refused").path, "");
    assert_eq!(simee_prototype::contract::contract().limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS"), 2000);
}

#[test]
fn backend_ids_follow_the_documented_shape() {
    assert!(is_backend_id("shop-1"));
    assert!(is_backend_id(&"a".repeat(31)));
    assert!(!is_backend_id(&"a".repeat(32)));
    assert!(!is_backend_id("-a") && !is_backend_id("A") && !is_backend_id(""));
}

#[test]
fn a_seed_gives_automobiles_stream() {
    // `new SeededRandom(1)` and `(42)` of AutoMobile, three draws each.
    let draws = |seed| {
        let mut random = Seeded::new(seed);
        [random.next(), random.next(), random.next()]
    };
    assert_eq!(draws(1), [0.6270739405881613, 0.002735721180215478, 0.5274470399599522]);
    assert_eq!(draws(42), [0.6011037519201636, 0.44829055899754167, 0.8524657934904099]);
    assert_eq!(draws(0), draws(1), "a seed of 0 counts as 1 there");
}

#[test]
fn a_url_under_the_mock_suffix_is_a_backends() {
    let found = target("wss://Shop.mock.automobile.invalid/rooms/a%20b?user=ana+b&x=%26&x=2").expect("a target");
    assert_eq!((found.backend.as_str(), found.path.as_str()), ("shop", "/rooms/a%20b"));
    assert_eq!(found.query, BTreeMap::from([("user".to_owned(), "ana b".to_owned()), ("x".to_owned(), "2".to_owned())]));
    // One that names no valid backend is still no address to look up.
    assert_eq!(target("http://a.b.mock.automobile.invalid:81").map(|t| (t.backend, t.path)), Some(("a.b".into(), "/".into())));
    for other in ["https://example.com/x.mock.automobile.invalid", "https://mock.automobile.invalid", "shop.mock.automobile.invalid", ""] {
        assert_eq!(target(other), None, "{other}");
    }
    assert_eq!(simee_prototype::mock::origin("shop"), "https://shop.mock.automobile.invalid");
}
