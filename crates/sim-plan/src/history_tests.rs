#![allow(clippy::unwrap_used)]
use super::*;

const NOW: u64 = 1_800_000_000_000;

/// A run of `plan` that started `days` ago, its tap taking `ms` and failing with `error`.
fn run(id: &str, plan: &str, device: &str, days: u64, ms: u64, error: Option<&str>) -> Value {
    let status = if error.is_some() { "failed" } else { "passed" };
    let mut tap = json!({"index": 1, "tool": "tapOn", "label": "log in", "status": status, "duration_ms": ms});
    let mut r = json!({"run": id, "plan": plan, "device": device, "status": status, "started_ms": NOW - days * DAY_MS, "duration_ms": ms + 100,
        "steps": [{"index": 0, "tool": "launchApp", "status": "passed", "duration_ms": 100}]});
    if let Some(e) = error {
        tap["error"] = json!(e);
        r["error"] = json!(format!("step 2 `tapOn`: {e}"));
    }
    r["steps"].as_array_mut().unwrap().push(tap);
    r
}

fn runs() -> Vec<Value> {
    vec![
        run("a1", "login", "pixel", 5, 1000, None),
        run("a2", "login", "pixel", 4, 9000, Some("no element matches within 15000 ms")),
        run("a3", "login", "iphone", 3, 9000, Some("no element matches within 14998 ms")),
        run("a4", "login", "pixel", 2, 2000, None),
        run("b1", "search", "pixel", 1, 500, None),
        run("old", "login", "pixel", 45, 60_000, Some("something else")),
    ]
}

fn filter() -> Filter {
    Filter { days: DAYS, limit: LIMIT, ..Filter::default() }
}

fn ids(answer: &Value) -> Vec<&str> {
    answer["runs"].as_array().unwrap().iter().map(|r| r["run"].as_str().unwrap()).collect()
}

#[test]
fn runs_are_listed_newest_first_and_narrowed() {
    let all = history(&runs(), &filter(), NOW);
    assert_eq!((ids(&all), &all["total"]), (vec!["b1", "a4", "a3", "a2", "a1"], &json!(5)), "the 45-day-old one is past `days`");
    assert_eq!(all["runs"][2]["failed_step"], json!({"index": 1, "tool": "tapOn", "label": "log in"}));

    let of = |f: Filter| history(&runs(), &f, NOW);
    let on_pixel = of(Filter { plan: Some("login".into()), device: Some("pixel".into()), oldest_first: true, ..filter() });
    assert_eq!(ids(&on_pixel), ["a1", "a2", "a4"]);
    assert_eq!(ids(&of(Filter { days: 60, ..filter() })).len(), 6);
    let latest = of(Filter { latest: true, ..filter() });
    assert_eq!(ids(&latest), ["b1", "a4"]);
    assert_eq!(latest["plans"][1]["runs"], 4, "the timings still cover every run");
    let two = of(Filter { limit: 2, ..filter() });
    assert_eq!((ids(&two), &two["total"]), (vec!["b1", "a4"], &json!(5)));

    // The failed runs alone, with the pass rate of all.
    let failed = of(Filter { status: Some("failed".into()), ..filter() });
    assert_eq!((ids(&failed), &failed["plans"][1]["pass_rate"]), (vec!["a3", "a2"], &json!(0.5)));
}

#[test]
fn a_plan_and_its_steps_have_their_times_and_pass_rate() {
    let a = history(&runs(), &filter(), NOW);
    let login = &a["plans"][1];
    assert_eq!((&login["plan"], &login["passed"], &login["failed"]), (&json!("login"), &json!(2), &json!(2)));
    // Of the passes: 1,100 and 2,100 ms. A failed run waited out its timeout.
    assert_eq!((&login["average_ms"], &login["deviation_ms"], &login["last_ms"]), (&json!(1600), &json!(500), &json!(2100)));
    let (launch, tap) = (&login["steps"][0], &login["steps"][1]);
    assert_eq!((&launch["pass_rate"], &launch["average_ms"]), (&json!(1.0), &json!(100)));
    assert_eq!((&tap["pass_rate"], &tap["average_ms"], &tap["last_status"]), (&json!(0.5), &json!(1500), &json!("passed")));

    // Runs that neither passed nor failed say nothing about either.
    let mut stopped = run("c1", "stopped", "pixel", 1, 5, None);
    stopped["status"] = json!("canceled");
    stopped["steps"] = json!([]);
    let c = &history(&[stopped], &filter(), NOW)["plans"][0];
    assert_eq!(
        (&c["runs"], &c["pass_rate"], &c["average_ms"], &c["last_status"]),
        (&json!(1), &Value::Null, &Value::Null, &json!("canceled"))
    );
}

#[test]
fn the_same_failure_with_other_numbers_is_one_group() {
    let mut all = runs();
    all.push(run("a5", "login", "pixel", 1, 9000, Some("the app stopped")));
    let a = history(&all, &filter(), NOW);
    let groups = a["failures"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{a}");
    let g = &groups[0];
    assert_eq!((&g["count"], &g["last_run"], &g["devices"]), (&json!(2), &json!("a3"), &json!(["iphone", "pixel"])));
    assert_eq!((&g["tool"], &g["error"]), (&json!("tapOn"), &json!("no element matches within 14998 ms")));
    assert_eq!((g["first_started_ms"].as_u64(), g["last_started_ms"].as_u64()), (Some(NOW - 4 * DAY_MS), Some(NOW - 3 * DAY_MS)));

    // A plan that failed before any step did.
    let early =
        json!({"run": "e", "plan": "p", "device": "d", "status": "failed", "started_ms": NOW, "error": "requires ios", "steps": []});
    let e = history(&[early], &filter(), NOW);
    assert_eq!((&e["failures"][0]["tool"], &e["failures"][0]["error"]), (&Value::Null, &json!("requires ios")));
}
