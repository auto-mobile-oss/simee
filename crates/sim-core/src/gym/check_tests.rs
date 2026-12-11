#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;

fn db(expect: Value) -> DbCheck {
    DbCheck { bundle_id: "a.b".into(), path: "databases/m.db".into(), sql: "select 1".into(), params: vec![], expect }
}

fn rows(rows: Value) -> Value {
    json!({"columns": ["n"], "rows": rows, "row_count": 1, "truncated": false})
}

#[test]
fn db_scalar_is_the_first_column_of_the_first_row() {
    assert!(eval_db(&db(json!(1)), &rows(json!([[1]]))).passed);
    assert!(eval_db(&db(json!(1)), &rows(json!([[1.0]]))).passed, "numbers compare by value");
    assert!(eval_db(&db(json!("1")), &rows(json!([[1]]))).passed, "a rendered parameter is text");
    assert!(!eval_db(&db(json!(1)), &rows(json!([[2]]))).passed);
    assert!(!eval_db(&db(json!(1)), &rows(json!([]))).passed, "no row is no value");
}

#[test]
fn db_expects_a_row_all_rows_or_none() {
    assert!(eval_db(&db(json!(["+1555", "hi"])), &rows(json!([["+1555", "hi"], ["x", "y"]]))).passed);
    assert!(eval_db(&db(json!([["a"], ["b"]])), &rows(json!([["a"], ["b"]]))).passed);
    assert!(!eval_db(&db(json!([["a"]])), &rows(json!([["a"], ["b"]]))).passed, "every row");
    assert!(eval_db(&db(Value::Null), &rows(json!([]))).passed);
    assert!(!eval_db(&db(Value::Null), &rows(json!([[1]]))).passed);
}

fn prefs(file: Option<&str>, expect: Value) -> PrefsCheck {
    PrefsCheck { bundle_id: "a.b".into(), file: file.map(Into::into), key: "dark".into(), expect }
}

fn stores() -> Value {
    json!([
        {"store": "ui", "values": {"dark": {"type": "bool", "value": true}}},
        {"store": "other", "values": {"dark": {"type": "string", "value": "no"}}},
        {"store": "broken", "error": "unreadable"},
    ])
}

#[test]
fn prefs_reads_the_typed_value_in_the_named_store() {
    assert!(eval_prefs(&prefs(Some("ui"), json!(true)), &stores()).passed);
    assert!(eval_prefs(&prefs(Some("ui.xml"), json!(true)), &stores()).passed);
    assert!(!eval_prefs(&prefs(Some("other"), json!(true)), &stores()).passed);
    assert!(eval_prefs(&prefs(None, json!("no")), &stores()).passed, "any store when none is named");
    let missing = eval_prefs(&PrefsCheck { key: "nope".into(), ..prefs(Some("ui"), json!(1)) }, &stores());
    assert!(!missing.passed && missing.detail.contains("isn't set"), "{}", missing.detail);
}

fn file(contains: Option<&str>) -> FileCheck {
    FileCheck { bundle_id: "a.b".into(), path: "files/n.txt".into(), contains: contains.map(Into::into) }
}

#[test]
fn file_exists_and_holds_text_even_in_binary() {
    let text = json!({"bytes": 5, "base64": "aGVsbG8=", "text": "hello"});
    assert!(eval_file(&file(None), &text).passed);
    assert!(eval_file(&file(Some("ell")), &text).passed);
    assert!(!eval_file(&file(Some("bye")), &text).passed);
    let binary = json!({"bytes": 4, "base64": "/wBhYg==", "text": null});
    assert!(eval_file(&file(Some("ab")), &binary).passed);
    assert!(!eval_file(&file(Some("")), &binary).passed, "an empty needle finds nothing in bytes");
}

fn frame() -> Value {
    json!({"windows": [{"id": 1, "root": {"id": "0", "role": "group", "children": [
        {"id": "0.0", "role": "button", "label": "Send", "children": []},
        {"id": "0.1", "role": "text", "native": {"text": "running late", "desc": "message"}, "children": []},
    ]}}]})
}

#[test]
fn observe_finds_a_node_by_text_or_description() {
    let by = |text: Option<&str>, desc: Option<&str>| ObserveCheck { text: text.map(Into::into), content_desc: desc.map(Into::into) };
    assert!(eval_observe(&by(Some("Send"), None), &frame()).passed);
    assert!(eval_observe(&by(Some("running late"), None), &frame()).passed, "native text");
    assert!(eval_observe(&by(None, Some("message")), &frame()).passed);
    assert!(eval_observe(&by(Some("running late"), Some("message")), &frame()).passed, "one node shows both");
    assert!(!eval_observe(&by(Some("Send"), Some("message")), &frame()).passed, "two nodes don't");
    assert!(!eval_observe(&by(Some("running"), None), &frame()).passed, "whole text");
}

#[test]
fn foreground_matches_the_app_and_a_short_activity() {
    let c = |activity: Option<&str>| ForegroundCheck { bundle_id: "com.x".into(), activity: activity.map(Into::into) };
    let fg = json!({"bundle_id": "com.x", "activity": "com.x.ui.Main"});
    assert!(eval_foreground(&c(None), &fg).passed);
    assert!(eval_foreground(&c(Some(".ui.Main")), &fg).passed);
    assert!(eval_foreground(&c(Some("Main")), &fg).passed);
    assert!(!eval_foreground(&c(Some("Other")), &fg).passed);
    assert!(!eval_foreground(&c(None), &json!({"bundle_id": "com.y"})).passed);
    assert!(!eval_foreground(&c(Some("Main")), &json!({"bundle_id": "com.x", "activity": null})).passed);
}

#[test]
fn log_lines_match_a_pattern_and_tag() {
    let c = |pattern: &str, tag: Option<&str>| LogCheck { pattern: pattern.into(), tag: tag.map(Into::into) };
    let lines = json!({"lines": ["I/Sms( 1): sent 42", "D/Other( 2): nothing"]});
    assert!(eval_log(&c(r"sent \d+", None), &lines).passed);
    assert!(eval_log(&c("sent", Some("Sms")), &lines).passed);
    assert!(!eval_log(&c("sent", Some("Other")), &lines).passed);
    assert!(eval_log(&c("nothing", None), &json!(["D/Other( 2): nothing"])).passed, "iOS answers a bare array");
    let bad = eval_log(&c("(", None), &lines);
    assert!(!bad.passed && bad.detail.contains("regular expression"));
}

#[test]
fn network_flows_match_host_method_and_path() {
    let c = |method: Option<&str>, path: Option<&str>| NetworkCheck {
        host: "API.example.com".into(),
        method: method.map(Into::into),
        path: path.map(Into::into),
    };
    let flows = json!([
        {"method": "POST", "host": "api.example.com", "path": "/v1/send?x=1", "status": 200},
        {"method": "GET", "host": "cdn.example.com", "url": "https://cdn.example.com/a/b"},
    ]);
    assert!(eval_network(&c(None, None), &flows).passed, "host case is ignored");
    assert!(eval_network(&c(Some("post"), Some("/v1/send")), &flows).passed, "query ignored");
    assert!(eval_network(&c(None, Some("/v1/*")), &flows).passed);
    assert!(!eval_network(&c(Some("GET"), None), &flows).passed);
    assert!(!eval_network(&c(None, Some("/v2")), &flows).passed);
    let cdn = NetworkCheck { host: "cdn.example.com".into(), method: None, path: Some("/a/b".into()) };
    assert!(eval_network(&cdn, &flows).passed, "the path of a url");
}

#[test]
fn answer_equals_or_matches() {
    let eq = AnswerCheck { equals: Some("42".into()), matches: None };
    let re = AnswerCheck { equals: None, matches: Some(r"^\d+ items?$".into()) };
    assert!(eval_answer(&eq, Some(" 42\n")).passed);
    assert!(!eval_answer(&eq, Some("43")).passed);
    assert!(eval_answer(&re, Some("3 items")).passed);
    assert!(!eval_answer(&re, Some("three")).passed);
    assert!(!eval_answer(&eq, None).passed, "no answer fails");
}

fn result(status: Status) -> CheckResult {
    CheckResult { index: 0, kind: "db", status, detail: String::new(), observed: Value::Null, via: None }
}

#[test]
fn the_score_is_the_fraction_passed_and_judges_are_apart() {
    let s = Score::of(&[result(Status::Pass), result(Status::Fail), result(Status::Error), result(Status::Pass), result(Status::Judge)]);
    assert_eq!((s.passed, s.failed, s.errors, s.total, s.judged), (2, 1, 1, 4, 1));
    assert_eq!(s.score, 0.5);
    assert!(!s.pass);
    let all = Score::of(&[result(Status::Pass), result(Status::Judge)]);
    assert!(all.pass && all.score == 1.0, "a judge doesn't hold the pass back");
    let none = Score::of(&[result(Status::Judge)]);
    assert!(!none.pass && none.score == 0.0, "nothing scored is no pass");
}

#[test]
fn a_result_reports_its_status_and_what_was_seen() {
    let check = Check::Answer(AnswerCheck { equals: Some("a".into()), matches: None });
    let r = CheckResult::from_verdict(3, &check, eval_answer(&AnswerCheck { equals: Some("a".into()), matches: None }, Some("b")));
    let j = r.to_json();
    assert_eq!(
        (j["index"].clone(), j["kind"].clone(), j["status"].clone(), j["passed"].clone()),
        (json!(3), json!("answer"), json!("fail"), json!(false))
    );
    assert_eq!(j["observed"], json!("b"));
    assert_eq!(CheckResult::error(0, &check, "no device").to_json()["status"], "error");
}
