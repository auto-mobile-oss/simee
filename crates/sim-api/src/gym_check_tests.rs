#![allow(clippy::unwrap_used)]

use super::*;

/// Answers from a function and records what was asked.
struct Fake<F: FnMut(&str, &Value) -> Result<Value, String>> {
    answer: F,
    asked: Vec<(String, Value)>,
    /// Whether the UI reader is up before the call (`None`: can't be told) and how often it was stopped.
    up: Option<bool>,
    stopped: usize,
}

impl<F: FnMut(&str, &Value) -> Result<Value, String>> Reader for Fake<F> {
    fn read(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        self.asked.push((method.to_owned(), p.clone()));
        (self.answer)(method, p)
    }

    fn ui_reader_running(&mut self, _: &Map<String, Value>) -> Option<bool> {
        self.up
    }

    fn stop_ui_reader(&mut self, _: &Map<String, Value>) -> Result<(), String> {
        self.stopped += 1;
        Ok(())
    }
}

fn fake<F: FnMut(&str, &Value) -> Result<Value, String>>(answer: F) -> Fake<F> {
    Fake { answer, asked: Vec::new(), up: Some(true), stopped: 0 }
}

fn target(platform: Platform) -> Target {
    Target { platform, base: base_params("dev-1", &json!({})) }
}

fn request(p: Value) -> Request {
    Request::parse(&p).unwrap()
}

fn statuses(out: &Value) -> Vec<&str> {
    out["results"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect()
}

const TASK: &str = r#"id: sms_send
platforms: [android, ios]
params:
  contact: {kind: person_name}
  body: {kind: sentence, words: [3, 3]}
goal: "Send {contact} '{body}'."
budget: {steps: 10, seconds: 60}
success:
  - db: {bundle_id: com.msg, path: databases/m.db, sql: "select count(*) from msg where addr=? and body=?", params: ["{contact.phone}", "{body}"], expect: 1}
precondition:
  - foreground: {bundle_id: com.msg}
"#;

#[test]
fn every_read_a_check_makes_is_a_read_in_the_catalog() {
    for m in READS {
        assert_eq!(crate::catalog::effect(m), Some(crate::catalog::Effect::Read), "{m}");
    }
}

#[test]
fn a_task_and_seed_render_the_checks_and_record_the_params() {
    let dir = sim_core::scratch::Scratch::new("gym-check");
    let path = dir.path().join("t.yaml");
    std::fs::write(&path, TASK).unwrap();
    let path = path.to_str().unwrap();
    let req = request(json!({"task": path, "seed": 7}));
    let again = request(json!({"task": path, "seed": 7}));
    assert_eq!(req.params, again.params, "one seed, one episode");
    let Check::Db(db) = &req.checks[0] else { panic!("{:?}", req.checks) };
    assert_eq!(db.params[0], json!(req.params.render("{contact.phone}").unwrap()));
    assert_eq!(db.params[1], json!(req.params.render("{body}").unwrap()));
    // The recorded params replay the same episode.
    let replay = request(json!({"task": path, "params": req.params.to_json()}));
    assert_eq!(replay.checks, req.checks);
    // The other list.
    assert!(matches!(request(json!({"task": path, "which": "precondition"})).checks[0], Check::Foreground(_)));
    // A parameterised check with nothing drawn says so.
    let err = Request::parse(&json!({"task": path})).unwrap_err();
    assert!(err.contains("names no parameter") && err.contains("seed"), "{err}");
}

#[test]
fn the_parameters_are_checked_before_anything_is_read() {
    let bad = |p: Value| Request::parse(&p).unwrap_err();
    assert!(bad(json!({})).contains("`task`"));
    assert!(bad(json!({"checks": "db"})).contains("list"));
    assert!(bad(json!({"checks": [], "which": "all"})).contains("success or precondition"));
    assert!(bad(json!({"checks": [{"nope": {}}]})).contains("unknown check kind"));
    assert!(bad(json!({"checks": [], "seed": 1})).contains("give `task`"));
    assert!(
        bad(json!({"checks": [], "seed": 1, "params": {}})).contains("not both")
            || bad(json!({"checks": [], "seed": 1, "params": {}})).contains("give `task`")
    );
    assert!(bad(json!({"task": "relative.yaml"})).contains("absolute"));
    assert!(bad(json!({"checks": [], "root": "yes"})).contains("true or false"));
    let many = vec![json!({"answer": {"equals": "a"}}); MAX_CHECKS + 1];
    assert!(bad(json!({"checks": many})).contains("more than"));
}

#[test]
fn answer_and_judge_checks_need_no_device() {
    let req = request(json!({"checks": [{"answer": {"equals": "42"}}, {"judge": {"rubric": "polite"}}], "answer": "42"}));
    assert!(!req.needs_device());
    let mut r = fake(|_, _| Err("no reads expected".into()));
    let out = run(&mut r, None, &req);
    assert!(r.asked.is_empty());
    assert_eq!(statuses(&out), ["pass", "judge"]);
    assert_eq!(
        (out["pass"].clone(), out["score"].clone(), out["total"].clone(), out["judged"].clone()),
        (json!(true), json!(1.0), json!(1), json!(1))
    );
    assert!(out.get("device").is_none());
}

#[test]
fn a_device_check_with_no_device_is_an_error_not_a_fail() {
    let req = request(json!({"checks": [{"foreground": {"bundle_id": "a.b"}}]}));
    let out = run(&mut fake(|_, _| Ok(Value::Null)), None, &req);
    assert_eq!(statuses(&out), ["error"]);
    assert_eq!(out["score"], json!(0.0));
}

#[test]
fn android_db_reads_the_container_path_with_positional_params() {
    let req = request(
        json!({"checks": [{"db": {"bundle_id": "com.msg", "path": "databases/m.db", "sql": "select count(*) from t where a=?", "params": ["x"], "expect": 2}}]}),
    );
    let mut r = fake(|m, _| match m {
        "db_query" => Ok(json!({"columns": ["n"], "rows": [[2]], "row_count": 1, "truncated": false})),
        other => Err(format!("unexpected {other}")),
    });
    let out = run(&mut r, Some(&target(Platform::Android)), &req);
    assert_eq!(statuses(&out), ["pass"]);
    let (m, q) = &r.asked[0];
    assert_eq!(m, "db_query");
    assert_eq!(q["path"], "data/user/0/com.msg/databases/m.db");
    assert_eq!(q["params"], json!({"1": "x"}));
    assert_eq!(q["device"], "dev-1");
    assert_eq!(out["platform"], "android");
}

#[test]
fn ios_finds_the_container_once_for_every_check_in_it() {
    let req = request(json!({"checks": [
        {"db": {"bundle_id": "com.msg", "path": "Library/m.db", "sql": "select 1", "expect": 1}},
        {"file": {"bundle_id": "com.msg", "path": "Documents/n.txt", "contains": "hi"}},
    ]}));
    let mut r = fake(|m, p| match m {
        "containers" => Ok(json!([{"bundle_id": "com.msg", "data": "Containers/Data/Application/U1"}])),
        "db_query" => {
            assert_eq!(p["path"], "Containers/Data/Application/U1/Library/m.db");
            Ok(json!({"columns": ["1"], "rows": [[1]]}))
        }
        "read" => {
            assert_eq!(p["path"], "Containers/Data/Application/U1/Documents/n.txt");
            Ok(json!({"bytes": 2, "base64": "aGk=", "text": "hi"}))
        }
        other => Err(format!("unexpected {other}")),
    });
    let out = run(&mut r, Some(&target(Platform::Ios)), &req);
    assert_eq!(statuses(&out), ["pass", "pass"]);
    assert_eq!(r.asked.iter().filter(|(m, _)| m == "containers").count(), 1);
    let none = run(&mut fake(|_, _| Ok(json!([]))), Some(&target(Platform::Ios)), &req);
    assert_eq!(statuses(&none), ["error", "error"]);
    assert!(none["results"][0]["detail"].as_str().unwrap().contains("is it installed"));
}

#[test]
fn a_release_app_falls_back_to_root_for_db_and_says_so() {
    let req = request(json!({"checks": [{"db": {"bundle_id": "com.msg", "path": "databases/m.db", "sql": "select 1", "expect": 1}}]}));
    let answer = |m: &str, p: &Value| {
        assert_eq!(m, "db_query");
        if p.get("root").is_some() {
            Ok(json!({"columns": ["1"], "rows": [[1]]}))
        } else {
            Err("com.msg isn't debuggable: the database methods reach an app's files through run-as".to_owned())
        }
    };
    let mut r = fake(answer);
    let out = run(&mut r, Some(&target(Platform::Android)), &req);
    assert_eq!(statuses(&out), ["pass"]);
    assert_eq!(out["results"][0]["via"], "root");
    assert_eq!(r.asked.len(), 2, "run-as first");
    // Switched off: the refusal is the result.
    let off = request(json!({"checks": req.checks.iter().map(Check::to_json).collect::<Vec<_>>(), "root": false}));
    let mut r = fake(answer);
    let out = run(&mut r, Some(&target(Platform::Android)), &off);
    assert_eq!(statuses(&out), ["error"]);
    assert_eq!(r.asked.len(), 1);
    // iOS has no root to fall back to.
    let mut r =
        fake(|m, _| if m == "containers" { Ok(json!([{"bundle_id": "com.msg", "data": "C"}])) } else { Err("isn't debuggable".into()) });
    assert_eq!(statuses(&run(&mut r, Some(&target(Platform::Ios)), &req)), ["error"]);
    // A root that can't read says both.
    let mut r = fake(|_, p| Err(if p.get("root").is_some() { "no su".to_owned() } else { "can't run as com.msg".to_owned() }));
    let out = run(&mut r, Some(&target(Platform::Android)), &req);
    let detail = out["results"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("can't run as") && detail.contains("as root: no su"), "{detail}");
}

#[test]
fn the_screen_is_read_once_for_every_check_that_looks_at_it() {
    let req = request(json!({"checks": [
        {"observe": {"text": "Sent"}}, {"observe": {"text": "Missing"}},
        {"foreground": {"bundle_id": "com.msg"}}, {"foreground": {"bundle_id": "com.msg", "activity": "Main"}},
    ]}));
    let mut r = fake(|m, _| match m {
        "observe" => Ok(json!({"windows": [{"root": {"label": "Sent", "children": []}}]})),
        "foreground" => Ok(json!({"bundle_id": "com.msg", "activity": "com.msg.Main"})),
        other => Err(format!("unexpected {other}")),
    });
    let out = run(&mut r, Some(&target(Platform::Android)), &req);
    assert_eq!(statuses(&out), ["pass", "fail", "pass", "pass"]);
    assert_eq!(r.asked.len(), 2);
    assert_eq!((out["passed"].clone(), out["failed"].clone(), out["score"].clone()), (json!(3), json!(1), json!(0.75)));
    assert_eq!(out["pass"], false);
}

#[test]
fn prefs_logs_and_network_read_what_they_name() {
    let req = request(json!({"since": 1000, "checks": [
        {"prefs": {"bundle_id": "com.msg", "file": "ui", "key": "dark", "expect": true}},
        {"log": {"pattern": "sent \\d+"}},
        {"network": {"host": "api.example.com", "method": "POST"}},
    ]}));
    let mut r = fake(|m, p| match m {
        "prefs_read" => {
            assert_eq!(p.get("fresh"), None, "fresh is iOS's");
            Ok(json!([{"store": "ui", "values": {"dark": {"type": "bool", "value": true}}}]))
        }
        "logs" => {
            assert_eq!(p["since"], 1000);
            Ok(json!({"lines": ["I/x: sent 3"]}))
        }
        "network_flows" => Ok(json!([
            {"method": "POST", "host": "api.example.com", "started_ms": 500},
            {"method": "GET", "host": "api.example.com", "started_ms": 1500},
        ])),
        other => Err(format!("unexpected {other}")),
    });
    let out = run(&mut r, Some(&target(Platform::Android)), &req);
    assert_eq!(statuses(&out), ["pass", "pass", "fail"], "the POST was before `since`: {out}");
}

#[test]
fn a_missing_file_fails_and_an_unreadable_one_errors() {
    let req = request(json!({"checks": [{"file": {"bundle_id": "com.msg", "path": "files/a.txt"}}]}));
    let t = target(Platform::Android);
    assert_eq!(statuses(&run(&mut fake(|_, _| Err("cat: no such file or directory".into())), Some(&t), &req)), ["fail"]);
    assert_eq!(statuses(&run(&mut fake(|_, _| Err("adb: device offline".into())), Some(&t), &req)), ["error"]);
}

#[test]
fn a_path_may_not_leave_the_container() {
    assert_eq!(join("data/user/0/a.b", "files/x").unwrap(), "data/user/0/a.b/files/x");
    assert_eq!(join("C/", "/x").unwrap(), "C/x");
    assert!(join("C", "../other/x").is_err());
    assert!(join("C", "a/../../x").is_err());
    assert!(join("C", "").is_err());
    let req = request(json!({"checks": [{"file": {"bundle_id": "com.msg", "path": "../x"}}]}));
    assert_eq!(statuses(&run(&mut fake(|_, _| Ok(json!({}))), Some(&target(Platform::Android)), &req)), ["error"]);
}

#[test]
fn a_reader_the_call_started_is_stopped_and_one_already_up_is_not() {
    let observed = |m: &str, _: &Value| match m {
        "observe" => Ok(json!({"windows": [{"root": {"label": "Sent", "children": []}}]})),
        other => Err(format!("unexpected {other}")),
    };
    let req = request(json!({"checks": [{"observe": {"text": "Sent"}}, {"observe": {"text": "Sent"}}]}));
    let mut down = fake(observed);
    down.up = Some(false);
    let out = run(&mut down, Some(&target(Platform::Android)), &req);
    assert_eq!((down.stopped, out["reader_stopped"].clone()), (1, json!(true)), "once, however many checks looked");
    assert_eq!(statuses(&out), ["pass", "pass"]);

    let mut up = fake(observed);
    assert!(run(&mut up, Some(&target(Platform::Android)), &req).get("reader_stopped").is_none());
    assert_eq!(up.stopped, 0, "a reader already up is left alone");

    let mut unknown = fake(observed);
    unknown.up = None;
    run(&mut unknown, Some(&target(Platform::Android)), &req);
    assert_eq!(unknown.stopped, 0, "a reader that can't be told is not stopped");

    // No `observe` check: the reader is never asked about, let alone stopped.
    let other = request(json!({"checks": [{"foreground": {"bundle_id": "a.b"}}]}));
    let mut f = fake(|_, _| Ok(json!({"bundle_id": "a.b"})));
    f.up = Some(false);
    run(&mut f, Some(&target(Platform::Android)), &other);
    assert_eq!(f.stopped, 0);
    // A stopped reader is stopped even when the checks failed.
    let mut failing = fake(|_, _| Err("boom".into()));
    failing.up = Some(false);
    let out = run(&mut failing, Some(&target(Platform::Android)), &req);
    assert_eq!((statuses(&out), failing.stopped), (vec!["error", "error"], 1));
}
