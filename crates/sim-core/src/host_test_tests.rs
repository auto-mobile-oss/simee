use super::*;

fn started(c: &str, t: &str) -> String {
    format!(r#"{{"event":"started","class":"{c}","test":"{t}"}}"#)
}

fn finished(c: &str, t: &str, status: &str, stack: Option<&str>) -> String {
    let stack = stack.map(|s| format!(r#","stack":"{s}""#)).unwrap_or_default();
    format!(r#"{{"event":"finished","class":"{c}","test":"{t}","status":"{status}","ms":7{stack}}}"#)
}

const DONE: &str = r#"{"event":"done","tests":2,"engines":["junit4","platform"]}"#;

fn file(lines: &[String]) -> String {
    lines.join("\n") + "\n"
}

#[test]
fn a_finished_run_reads_in_order_and_passes() {
    let text = file(&[
        started("A", "one"),
        finished("A", "one", "ok", None),
        started("A", "two"),
        finished("A", "two", "ignored", None),
        DONE.to_owned(),
    ]);
    let events = parse(&text);
    assert!(events.done && events.unfinished.is_empty() && events.unreadable == 0);
    assert_eq!(events.engines, ["junit4", "platform"]);
    let run = build(events, Ending::Completed);
    assert!(run.passed());
    assert_eq!(run.status(), "passed");
    assert_eq!(run.summary(), "OK (1 test)", "an ignored test isn't run");
    let v = run.to_json();
    assert_eq!((v["tests"].as_u64(), v["ok"].as_u64(), v["ignored"].as_u64()), (Some(2), Some(1), Some(1)));
    assert_eq!(v["results"][0]["code"], 0);
    assert_eq!(v["results"][1]["code"], -3);
    assert_eq!(v["results"][0]["current"], 1);
    assert_eq!(v["ending"], json!({"kind": "completed"}));
}

#[test]
fn failures_and_errors_fail_the_run_and_keep_their_stacks() {
    let text = file(&[
        started("A", "f"),
        finished("A", "f", "failure", Some("java.lang.AssertionError: no\\n\\tat A.f")),
        started("A", "e"),
        finished("A", "e", "error", Some("boom")),
        started("A", "a"),
        finished("A", "a", "assumption_failure", None),
        DONE.to_owned(),
    ]);
    let run = build(parse(&text), Ending::Completed);
    assert!(!run.passed());
    assert_eq!(run.status(), "failed");
    assert_eq!(run.summary(), "FAILURES!!! Tests run: 2, Failures: 2");
    let v = run.to_json();
    assert_eq!((v["failures"].as_u64(), v["errors"].as_u64(), v["assumption_failures"].as_u64()), (Some(1), Some(1), Some(1)));
    assert_eq!(v["results"][0]["code"], -2);
    assert_eq!(v["results"][1]["code"], -1);
    assert_eq!(v["results"][2]["code"], -4);
    assert_eq!(v["results"][0]["stack"], "java.lang.AssertionError: no\n\tat A.f");
    assert!(v["results"][2].get("stack").is_none());
}

#[test]
fn a_test_that_calls_system_exit_is_an_error_and_never_a_pass() {
    // The runner wrote `started` and the process ended: no `finished`, no `done`.
    let text = file(&[started("A", "ok"), finished("A", "ok", "ok", None), started("A", "exits")]);
    let run = build(parse(&text), Ending::Exited { code: 0 });
    assert!(!run.passed());
    assert_eq!(run.status(), "exit");
    let last = run.tests.last().expect("the test that was running");
    assert_eq!((last.test.as_str(), last.status), ("exits", Status::Error));
    assert!(last.stack.as_deref().is_some_and(|s| s.contains("exited with code 0") && s.contains("System.exit")), "{:?}", last.stack);
    let v = run.to_json();
    assert_eq!(v["ending"], json!({"kind": "exit", "exit_code": 0, "during": {"class": "A", "test": "exits"}}));
}

#[test]
fn a_hang_is_a_timeout_and_a_signal_is_a_crash() {
    let text = file(&[started("A", "spins")]);
    let run = build(parse(&text), Ending::TimedOut { secs: 30 });
    assert_eq!(run.status(), "timeout");
    assert!(run.tests[0].stack.as_deref().is_some_and(|s| s.contains("30 s timeout")));
    assert_eq!(run.to_json()["ending"]["timeout_s"], 30);

    let run = build(parse(&text), Ending::Crashed { signal: 11 });
    assert_eq!(run.status(), "crash");
    assert_eq!(run.to_json()["ending"], json!({"kind": "crash", "signal": 11, "during": {"class": "A", "test": "spins"}}));
    assert!(!run.passed());
}

#[test]
fn a_process_that_ends_with_no_done_is_never_completed() {
    // Every test passed, then the runner's process ended before it wrote `done`.
    let text = file(&[started("A", "t"), finished("A", "t", "ok", None)]);
    let run = build(parse(&text), Ending::Completed);
    assert_eq!(run.status(), "exit");
    assert!(!run.passed());
    assert!(run.notes.iter().any(|n| n.contains("between tests")), "{:?}", run.notes);
}

#[test]
fn an_empty_results_file_is_no_tests_or_an_early_death() {
    let run = build(parse(""), Ending::Exited { code: 1 });
    assert_eq!((run.status(), run.passed(), run.tests.len()), ("exit", false, 0));
    assert!(run.notes.iter().any(|n| n.contains("code 1")), "{:?}", run.notes);
    let none = build(parse(&file(&[DONE.to_owned()])), Ending::Completed);
    assert_eq!((none.status(), none.passed()), ("no_tests", false), "a run that found nothing is not a pass");
    assert_eq!(none.summary(), "OK (0 tests)");
}

#[test]
fn a_torn_last_line_is_counted_and_the_records_before_it_count() {
    let mut text = file(&[started("A", "t"), finished("A", "t", "ok", None), started("A", "u")]);
    text.push_str(r#"{"event":"finished","class":"A","te"#);
    let events = parse(&text);
    assert_eq!(events.unreadable, 1);
    assert_eq!(events.tests.len(), 1);
    assert_eq!(events.unfinished, [("A".into(), "u".into())]);
    let run = build(events, Ending::Crashed { signal: 9 });
    assert!(run.notes.iter().any(|n| n.contains("1 line(s)")), "{:?}", run.notes);
}

#[test]
fn an_unknown_status_is_unreadable_not_a_pass() {
    let events = parse(&file(&[started("A", "t"), finished("A", "t", "great", None)]));
    assert_eq!((events.tests.len(), events.unreadable), (0, 1));
    assert_eq!(events.unfinished, [("A".into(), "t".into())], "the test never finished as far as the host can tell");
}

#[test]
fn a_class_level_error_counts_as_a_test_with_a_name_in_angle_brackets() {
    let text = file(&[started("A", "<class>"), finished("A", "<class>", "error", Some("NoClassDefFoundError")), DONE.to_owned()]);
    let run = build(parse(&text), Ending::Completed);
    assert_eq!(run.status(), "failed");
    assert_eq!(run.by_class().get("A"), Some(&(1, 1)));
}

#[test]
fn stacks_are_cut_on_a_character_boundary() {
    let long = "é".repeat(STACK_MAX);
    let cut = bound_stack(&long);
    assert!(cut.len() <= STACK_MAX && cut.chars().all(|c| c == 'é'));
    assert_eq!(bound_stack("short"), "short");
}

#[test]
fn shards_merge_into_one_run_with_the_first_bad_ending() {
    let ok = build(parse(&file(&[started("A", "t"), finished("A", "t", "ok", None), DONE.to_owned()])), Ending::Completed);
    let hung = build(parse(&file(&[started("B", "h")])), Ending::TimedOut { secs: 5 });
    let merged = merge(vec![ok.clone(), hung, ok]);
    assert_eq!(merged.status(), "timeout");
    assert_eq!(merged.tests.iter().map(|t| t.class.as_str()).collect::<Vec<_>>(), ["A", "A", "B"], "grouped by class");
    assert_eq!(merged.during, Some(("B".into(), "h".into())));
    assert_eq!(merge(vec![]).status(), "no_tests");
}

#[test]
fn status_codes_are_instrumentations() {
    let codes: Vec<i32> =
        [Status::Ok, Status::Error, Status::Failure, Status::Ignored, Status::AssumptionFailure].iter().map(|s| s.code()).collect();
    assert_eq!(codes, [0, -1, -2, -3, -4]);
    for s in [Status::Ok, Status::Error, Status::Failure, Status::Ignored, Status::AssumptionFailure] {
        assert_eq!(Status::parse(s.name()), Some(s));
    }
}

#[test]
fn the_runners_class_list_reads_into_events() {
    let events =
        parse("{\"event\":\"class\",\"name\":\"a.B\"}\n{\"event\":\"class\",\"name\":\"a.C\"}\n{\"event\":\"done\",\"engines\":[]}\n");
    assert_eq!(events.classes, ["a.B", "a.C"]);
    assert!(events.done && events.tests.is_empty());
}

#[test]
fn shards_split_the_sorted_classes_round_robin_with_none_empty() {
    let names: Vec<String> = ["d", "a", "c", "b", "e"].map(String::from).to_vec();
    assert_eq!(shard(&names, 2), [vec!["a", "c", "e"], vec!["b", "d"]]);
    assert_eq!(shard(&names, 1), [vec!["a", "b", "c", "d", "e"]]);
    assert_eq!(shard(&names, 9).len(), 5, "no more shards than classes");
    assert_eq!(shard(&names, 0).len(), 1, "zero jobs is one");
    assert!(shard(&[], 4).is_empty(), "nothing to run is no shard");
    let dup: Vec<String> = ["a", "a", "b"].map(String::from).to_vec();
    assert_eq!(shard(&dup, 2), [vec!["a"], vec!["b"]]);
}

#[test]
fn globs_match_any_run_and_nothing_else() {
    assert!(glob("a.b.C", "a.b.C") && !glob("a.b.C", "a.b.CD") && !glob("a.b.C", "a.b"));
    assert!(glob("a.*", "a.b.C") && glob("*Test", "x.FooTest") && glob("*", "") && glob("a*c*e", "abcde"));
    assert!(!glob("a*c", "abx") && !glob("*Test", "x.FooTests") && !glob("", "x"));
    assert!(glob("test*", "testAddition") && !glob("test*", "atest"));
}

#[test]
fn a_filter_is_a_class_part_and_an_optional_method_part() {
    assert_eq!(split_filter("a.B#m"), ("a.B", Some("m")));
    assert_eq!(split_filter("a.*"), ("a.*", None));
    for ok in ["a.B", "a.B#m", "a.*", "*Test#test*", "a.B#*", "a.B#adds two, 'numbers(x)"] {
        assert!(check_filter(ok).is_ok(), "{ok}");
    }
    for bad in ["", "#m", "a.B#", "a.B\n", "a.B#m\t"] {
        let e = check_filter(bad).expect_err(bad);
        assert!(e.contains("Class#method"), "{e}");
    }
}

#[test]
fn tests_are_grouped_by_class_in_name_order_and_keep_their_order_within_one() {
    let text = file(&[
        started("B", "two"),
        finished("B", "two", "ok", None),
        started("A", "z"),
        finished("A", "z", "ok", None),
        started("B", "one"),
        finished("B", "one", "ok", None),
        started("A", "a"),
        finished("A", "a", "ok", None),
        DONE.to_owned(),
    ]);
    let run = build(parse(&text), Ending::Completed);
    let order: Vec<(&str, &str)> = run.tests.iter().map(|t| (t.class.as_str(), t.test.as_str())).collect();
    assert_eq!(order, [("A", "z"), ("A", "a"), ("B", "two"), ("B", "one")]);
}

fn class(event: &str, name: &str) -> String {
    format!(r#"{{"event":"{event}","name":"{name}"}}"#)
}

#[test]
fn a_death_names_every_class_that_did_not_get_to_its_end() {
    let text = file(&[
        class("class", "A"),
        class("class", "B"),
        class("class", "C"),
        class("class", "D"),
        started("A", "t"),
        finished("A", "t", "ok", None),
        class("class_done", "A"),
        started("B", "dies"),
        started("C", "one"),
        finished("C", "one", "ok", None),
    ]);
    let run = build(parse(&text), Ending::Crashed { signal: 6 });
    let bad: Vec<(&str, &str)> = run.tests.iter().filter(|t| t.status.is_bad()).map(|t| (t.class.as_str(), t.test.as_str())).collect();
    assert_eq!(bad, [("B", "dies"), ("C", WHOLE_CLASS), ("D", WHOLE_CLASS)]);
    let why = |class: &str| run.tests.iter().rfind(|t| t.class == class).and_then(|t| t.stack.clone()).unwrap_or_default();
    assert!(why("C").contains("signal 6 before the end of this class"), "{}", why("C"));
    assert!(why("D").contains("signal 6 before this class ran"), "{}", why("D"));
    assert_eq!(run.during, Some(("B".to_owned(), "dies".to_owned())));
}

#[test]
fn every_test_in_flight_is_an_error_when_tests_run_side_by_side() {
    let text = file(&[started("A", "one"), started("A", "two"), started("A", "three"), finished("A", "two", "ok", None)]);
    let run = build(parse(&text), Ending::TimedOut { secs: 5 });
    let bad: Vec<&str> = run.tests.iter().filter(|t| t.status.is_bad()).map(|t| t.test.as_str()).collect();
    assert_eq!(bad, ["one", "three"]);
}

#[test]
fn a_class_the_runner_forgot_fails_a_run_that_finished() {
    let text = file(&[class("class", "A"), DONE.to_owned()]);
    let run = build(parse(&text), Ending::Completed);
    assert_eq!((run.status(), run.tests.len()), ("failed", 1));
}

#[test]
fn a_class_d8_refused_is_an_error_naming_it_and_never_a_pass() {
    let ok = || build(parse(&file(&[started("x.A", "t"), finished("x.A", "t", "ok", None), DONE.to_owned()])), Ending::Completed);
    let refused = |class: &str, test: bool| Rejected { class: class.into(), reason: "Method name 'a,b' can't be".into(), test };
    let all = [refused("x.B", true), refused("x.B$a, b$1", true), refused("y.C", true), refused("lib.D", false)];
    let run = with_rejected(ok(), &all, None);
    let bad: Vec<&str> = run.tests.iter().filter(|t| t.status.is_bad()).map(|t| t.class.as_str()).collect();
    assert_eq!((run.status(), bad), ("failed", vec!["x.B", "y.C"]));
    assert!(run.tests[1].stack.as_deref().is_some_and(|s| s.contains("D8 refused it: Method name 'a,b'")));
    assert!(run.notes.iter().any(|n| n.contains("lib.D")), "{:?}", run.notes);
    assert!(with_rejected(ok(), &all, Some("x.A")).passed(), "a class the filter leaves out is not this run's");
    assert_eq!(with_rejected(ok(), &all, Some("x.*")).count(Status::Error), 1);
}

#[test]
fn a_process_that_dies_reading_the_classes_names_them_all() {
    let text = r#"{"event":"selected","name":"a.A"}
{"event":"selected","name":"a.B"}
{"event":"started","class":"a.A","test":"<class>"}
{"event":"finished","class":"a.A","test":"<class>","status":"error","ms":0,"stack":"no"}"#;
    let run = build(parse(text), Ending::Exited { code: 1 });
    let got: Vec<_> = run.tests.iter().map(|t| (t.class.as_str(), t.status)).collect();
    assert_eq!(got, [("a.A", Status::Error), ("a.B", Status::Error)]);
    assert!(run.tests[1].stack.as_deref().is_some_and(|s| s.contains("holds tests")), "{:?}", run.tests[1]);
    // Once the classes with tests are named, the others held none.
    let run = build(parse(&format!("{text}\n{{\"event\":\"announced\"}}")), Ending::Exited { code: 1 });
    assert_eq!(run.tests.len(), 1);
}

#[test]
fn a_class_nested_in_a_refused_one_is_that_ones_error() {
    let rejected = [Rejected { class: "a.R".into(), reason: "odd name".into(), test: true }];
    let text = r#"{"event":"finished","class":"a.R$In","test":"<class>","status":"error","ms":0,"stack":"no a.R"}
{"event":"done"}"#;
    let classes = |filter| -> Vec<String> {
        with_rejected(build(parse(text), Ending::Completed), &rejected, filter).tests.into_iter().map(|t| t.class).collect()
    };
    assert_eq!(classes(None), ["a.R"]);
    assert_eq!(classes(Some("a.R$In")), ["a.R$In"], "asked for by its own name, it answers for itself");
}

#[test]
fn a_refused_nested_class_counts_when_the_filter_names_its_outer_class() {
    let rejected = [Rejected { class: "f.NestTest$Bad".into(), reason: "odd name".into(), test: true }];
    let text = r#"{"event":"finished","class":"f.NestTest","test":"outer","status":"ok","ms":0}
{"event":"done"}"#;
    let run = |filter| with_rejected(build(parse(text), Ending::Completed), &rejected, filter);
    for filter in [None, Some("f.NestTest"), Some("f.NestTest#outer"), Some("*Test"), Some("f.NestTest$Bad")] {
        assert!(!run(filter).passed() && run(filter).tests.iter().any(|t| t.class == "f.NestTest$Bad"), "{filter:?}");
    }
    assert!(run(Some("f.Other")).passed());
    assert!(!selects_class(Some("f.Nest"), "f.NestTest$Bad"), "a prefix that isn't a class");
    // The nested class asked for alone is said though its outer one was refused too.
    let both = ["f.NestTest", "f.NestTest$Bad"].map(|c| Rejected { class: c.into(), reason: "odd".into(), test: true });
    let one = with_rejected(build(parse("{\"event\":\"done\"}"), Ending::Completed), &both, Some("*Bad"));
    assert_eq!(one.tests.iter().map(|t| t.class.as_str()).collect::<Vec<_>>(), ["f.NestTest$Bad"]);
}
