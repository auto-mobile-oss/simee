#![allow(clippy::unwrap_used)]
use serde_json::json;
use sim_core::scratch::Scratch;

use super::*;

fn keep(state: &Path, run: &str, record: Value) {
    let dir = plans_dir(state).join(run);
    std::fs::create_dir_all(&dir).unwrap();
    let mut r =
        json!({"run": run, "plan": "login", "device": "pixel", "status": "passed", "started_ms": wall_ms(), "duration_ms": 5, "steps": []});
    for (k, v) in record.as_object().unwrap() {
        r[k] = v.clone();
    }
    std::fs::write(dir.join("record.json"), r.to_string()).unwrap();
}

#[test]
fn the_records_on_disk_are_listed_as_they_now_stand() {
    let dir = Scratch::new("simee-plan-runs");
    let all = |p: Value| answer(&dir, &parse(&p).unwrap(), None);
    assert_eq!(all(json!({}))["runs"], json!([]), "no run yet");
    keep(&dir, "one", json!({}));
    // A process that is gone: no host has a pid this high.
    keep(&dir, "gone", json!({"status": "running", "pid": 2147483646}));
    std::fs::create_dir_all(plans_dir(&dir).join("torn")).unwrap();
    std::fs::write(plans_dir(&dir).join("torn").join("record.json"), "{\"run\":").unwrap();

    let a = all(json!({}));
    assert_eq!(a["total"], 2, "{a}");
    let gone = all(json!({"status": "interrupted"}));
    assert_eq!((&gone["runs"][0]["run"], &gone["total"]), (&json!("gone"), &json!(1)), "{gone}");
    assert_eq!((&a["plans"][0]["runs"], &a["plans"][0]["pass_rate"]), (&json!(2), &json!(1.0)));
}

#[test]
fn a_wrong_filter_says_what_it_takes() {
    for (p, why) in [
        (json!({"status": "green"}), "`status` is one of"),
        (json!({"order": "up"}), "`order` is desc"),
        (json!({"limit": 0}), "`limit` is a whole number from 1 to 500"),
        (json!({"days": -1}), "`days` is a whole number"),
    ] {
        let e = parse(&p).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    let d = parse(&json!({"plan": null, "status": ""})).unwrap();
    assert_eq!((d.plan, d.status, d.days, d.limit), (None, None, DAYS, LIMIT));
}

#[test]
fn runs_within_some_devices_leave_the_others_out_of_every_count() {
    let dir = Scratch::new("simee-plan-runs-within");
    keep(&dir, "mine", json!({}));
    keep(&dir, "other", json!({"device": "tablet", "status": "failed", "error": "no button"}));
    keep(&dir, "nowhere", json!({"device": null}));
    let filter = parse(&json!({})).unwrap();
    assert_eq!(answer(&dir, &filter, None)["total"], 3);
    let a = answer(&dir, &filter, Some(&json!({"devices": ["pixel"]})));
    assert_eq!((&a["total"], &a["runs"][0]["run"], &a["failures"]), (&json!(1), &json!("mine"), &json!([])), "{a}");
    assert_eq!((&a["plans"][0]["runs"], &a["plans"][0]["failed"]), (&json!(1), &json!(0)), "{a}");
    assert_eq!(answer(&dir, &filter, Some(&json!({})))["total"], 0, "none named: none shown");
}
