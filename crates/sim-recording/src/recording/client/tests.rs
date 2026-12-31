#![allow(clippy::unwrap_used)]

use serde_json::json;
use sim_core::clock::Snapshot;

use super::*;

const S: i64 = 1_000_000_000;

fn row(v: Value) -> Result<Checked, String> {
    check(&v, Stamps::Recording, Place::Rows(0))
}

fn refused(v: Value) -> String {
    row(v).unwrap_err()
}

fn placed(ledger: &Ledger, now: i64, rows: Vec<Value>) -> Result<Batch, String> {
    let rows = rows.iter().enumerate().map(|(i, v)| check(v, Stamps::Recording, Place::Rows(i))).collect::<Result<_, _>>()?;
    ledger.place(rows, now)
}

fn values(b: &Batch) -> Vec<Value> {
    b.lines.iter().map(|(_, l)| serde_json::from_slice(l).unwrap()).collect()
}

fn timeline(end_ns: u64) -> Timeline {
    Timeline { map: ClockMap::new(Snapshot { mono_ns: 500, unix_ns: 1_700_000_000_000_400_000 }), origin_mono_ns: 500, end_ns }
}

fn imported(rows: &[Value], stamps: Stamps, on: &Timeline) -> Result<Batch, String> {
    arrange(rows.iter().enumerate().map(|(i, v)| check(v, stamps, Place::Rows(i))), stamps, on)
}

#[test]
fn a_track_name_is_one_plain_file_name_on_every_host() {
    for good in ["agent", "steps-2", "0", "a_b", &"x".repeat(32), "com", "com10", "console"] {
        assert_eq!(check_name(good), Ok(()), "{good}");
    }
    for bad in [
        "",
        "..",
        "../x",
        "a/b",
        "a\\b",
        "a.b",
        ".x",
        "-x",
        "_x",
        "Agent",
        "ägent",
        "a b",
        "a\0",
        "a\n",
        &"x".repeat(33),
        "con",
        "nul",
        "com1",
        "lpt9",
        "events",
        "logs",
        "device_state",
        "client",
    ] {
        assert!(check_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_label_and_a_color_are_checked_and_an_empty_one_clears() {
    assert_eq!(check_label(" Agent "), Ok(Some("Agent".into())));
    assert_eq!(check_label("  "), Ok(None));
    assert!(check_label(&"é".repeat(80)).is_ok() && check_label(&"é".repeat(81)).is_err());
    assert!(check_label("a\nb").is_err());
    assert_eq!(check_color("#A0b1C2"), Ok(Some("#a0b1c2".into())));
    assert_eq!(check_color(""), Ok(None));
    for bad in ["red", "#fff", "#12345g", "#1234567", "123456", "#12345é"] {
        assert!(check_color(bad).is_err(), "{bad}");
    }
}

#[test]
fn every_kind_is_written_with_its_time_first() {
    let b = placed(
        &Ledger::default(),
        100,
        vec![
            json!({"t_ns": 1, "kind": "point", "title": "p", "body": "b", "data": {"x": [1]}}),
            json!({"t_ns": 2, "kind": "span", "id": "a1", "parent": "a0", "d_ns": 9, "title": "s", "ok": true}),
            json!({"t_ns": 3, "kind": "text", "role": "assistant", "body": ""}),
            json!({"t_ns": 4, "kind": "call", "id": "c7", "open": true, "title": "tap", "args": {"x": 1}}),
            json!({"t_ns": 5, "kind": "log", "level": "warn", "source": "harness", "body": "slow"}),
            json!({"t_ns": 6, "kind": "end", "id": "c7", "ok": false, "error": "no such view"}),
            json!({"kind": "point", "title": "now"}),
        ],
    )
    .unwrap();
    assert_eq!(
        values(&b),
        [
            json!({"t": 1, "kind": "point", "title": "p", "body": "b", "data": {"x": [1]}}),
            json!({"t": 2, "kind": "span", "id": "a1", "parent": "a0", "d": 9, "title": "s", "ok": true}),
            json!({"t": 3, "kind": "text", "role": "assistant", "body": ""}),
            json!({"t": 4, "kind": "call", "id": "c7", "open": true, "title": "tap", "args": {"x": 1}}),
            json!({"t": 5, "kind": "log", "level": "warn", "source": "harness", "body": "slow"}),
            json!({"t": 6, "kind": "end", "id": "c7", "ok": false, "error": "no such view"}),
            json!({"t": 100, "kind": "point", "title": "now"}),
        ]
    );
    assert!(b.lines.iter().all(|(t, l)| l.starts_with(format!("{{\"t\":{t},").as_bytes())));
    assert_eq!((b.after.rows, b.after.bytes), (7, b.lines.iter().map(|(_, l)| l.len() as u64 + 1).sum()));
}

#[test]
fn a_row_that_is_not_understood_is_refused_with_what_would_be() {
    for (bad, says) in [
        (json!(3), "a JSON object"),
        (json!({"title": "x"}), "`kind` is one of"),
        (json!({"kind": "note", "title": "x"}), "`kind` is one of"),
        (json!({"kind": 3}), "`kind` is text"),
        (json!({"kind": "point"}), "needs `title`"),
        (json!({"kind": "point", "title": " "}), "needs `title`"),
        (json!({"kind": "point", "title": null}), "needs `title`"),
        (json!({"kind": "point", "title": "x", "caption": 1}), "it has a field that a `point` doesn't; it takes `t_ns`, `title`"),
        (json!({"kind": "point", "title": "x", "caption": 1, "x": 2}), "it has 2 fields"),
        (json!({"kind": "point", "title": "x", "t": 1}), "is `t_ns`"),
        (json!({"kind": "point", "title": "x", "t_ns": -1}), "0 or more"),
        (json!({"kind": "point", "title": "x", "t_ns": 1.5}), "0 or more"),
        (json!({"kind": "point", "title": "x", "t_ns": "1"}), "0 or more"),
        (json!({"kind": "text", "body": "x"}), "needs `role`"),
        (json!({"kind": "text", "role": "a\nb", "body": "x"}), "`role` is 1 to 64"),
        (json!({"kind": "log", "level": "loud", "body": "x"}), "`level` is one of"),
        (json!({"kind": "span", "title": "x"}), "needs `d_ns`"),
        (json!({"kind": "span", "title": "x", "open": true}), "needs an `id`"),
        (json!({"kind": "span", "title": "x", "id": "a", "open": true, "d_ns": 1}), "not both"),
        (json!({"kind": "span", "title": "x", "d_ns": u64::MAX}), "too large"),
        (json!({"kind": "call", "title": "x", "id": "é".repeat(33)}), "`id` is 1 to 64"),
        (json!({"kind": "call", "title": "x", "ok": "yes"}), "true or false"),
        (json!({"kind": "end"}), "needs `id`"),
        (json!({"kind": "end", "id": "a", "title": "x"}), "`title` isn't a field of a `end`"),
    ] {
        let e = refused(bad.clone());
        assert!(e.contains(says) && e.starts_with("`rows[0]`: "), "{bad}: {e}");
    }
}

#[test]
fn nesting_and_size_have_limits() {
    let nested = |n: usize| (0..n).fold(json!(1), |v, i| if i % 2 == 0 { json!([v]) } else { json!({"k": v}) });
    for part in ["args", "result", "data"] {
        let of = |n: usize| row(json!({"kind": "call", "title": "x", part: nested(n)}));
        assert!(of(MAX_DEPTH).is_ok(), "{part}");
        assert!(of(MAX_DEPTH + 1).unwrap_err().contains("16 deep"), "{part}");
    }
    let sized = |n: usize| placed(&Ledger::default(), 9, vec![json!({"kind": "point", "title": "x", "body": "b".repeat(n)})]);
    let empty = sized(0).unwrap().lines[0].1.len();
    assert_eq!(sized(MAX_ROW_BYTES - empty).unwrap().lines[0].1.len(), MAX_ROW_BYTES);
    let e = sized(MAX_ROW_BYTES - empty + 1).unwrap_err();
    assert!(e.contains("at most 16384") && e.contains("`rows[0]`"), "{e}");
}

#[test]
fn a_marked_secret_is_replaced_and_only_its_pointer_kept() {
    let sent = json!({"kind": "call", "title": "log in", "body": "hunter2", "args": {"user": "ann", "password": "hunter2", "a/b": ["hunter2", 1]},
        "error": "bad: hunter2", "secret": ["/args/password", "/args/a~1b/0", "/body", "/error", "/body"]});
    let b = placed(&Ledger::default(), 7, vec![sent]).unwrap();
    assert_eq!(
        values(&b),
        [
            json!({"t": 7, "kind": "call", "title": "log in", "body": REDACTED, "args": {"user": "ann", "password": REDACTED, "a/b": [REDACTED, 1]},
            "error": REDACTED, "redacted": ["/args/password", "/args/a~1b/0", "/body", "/error"]})
        ]
    );
    assert_eq!(b.redacted, 4);
    assert!(!String::from_utf8_lossy(&b.lines[0].1).contains("hunter2"));

    // One inside another, in either order.
    for secret in [json!(["/args", "/args/password"]), json!(["/args/password", "/args"])] {
        let b =
            placed(&Ledger::default(), 7, vec![json!({"kind": "call", "title": "x", "args": {"password": "hunter2"}, "secret": secret})])
                .unwrap();
        assert_eq!((&values(&b)[0]["args"], &values(&b)[0]["redacted"]), (&json!(REDACTED), &secret));
    }
}

#[test]
fn a_secret_pointer_that_cannot_be_followed_is_refused_and_no_error_quotes_the_value() {
    let with = |secret: Value| refused(json!({"kind": "call", "title": "x", "args": {"password": "hunter2"}, "secret": secret}));
    for (secret, says) in [
        (json!(["/args/pass"]), "matches nothing"),
        (json!(["args/password"]), "isn't a JSON pointer inside"),
        (json!([""]), "isn't a JSON pointer inside"),
        (json!(["/kind"]), "isn't a JSON pointer inside"),
        (json!(["/secret/0"]), "isn't a JSON pointer inside"),
        (json!(["hunter2"]), "`secret[0]` isn't"),
        (json!(["/args/password", "/args/hunter2"]), "`secret[1]` matches nothing"),
        (json!([1]), "JSON pointers"),
        (json!("/args/password"), "is a list"),
        (json!(vec!["/args"; MAX_SECRETS + 1]), "at most 64"),
    ] {
        let e = with(secret.clone());
        assert!(e.contains(says) && !e.contains("hunter2"), "{secret}: {e}");
    }
    // A row refused for something else says nothing of its values either.
    for bad in [
        json!({"kind": "call", "title": {"p": "hunter2"}}),
        json!({"kind": "call", "title": "x", "id": "hunter2\n"}),
        json!({"kind": "call", "title": "x", "t_ns": "hunter2"}),
        json!({"kind": "log", "body": "x", "level": "hunter2"}),
        json!({"kind": "hunter2"}),
        json!({"kind": "point", "title": "x", "hunter2": 1}),
        json!({"kind": "point", "title": "x", "hunter2": 1, "role": "hunter2"}),
    ] {
        assert!(!refused(bad.clone()).contains("hunter2"), "{bad}");
    }
    let e = check_lines(b"{\"kind\": hunter2}", Stamps::Recording).next().unwrap().unwrap_err();
    assert!(e.starts_with("line 1 ") && !e.contains("hunter2"), "{e}");
}

#[test]
fn live_rows_never_go_before_the_last_one() {
    let point = |t: i64| json!({"kind": "point", "title": "x", "t_ns": t});
    let first = placed(&Ledger::default(), 10 * S, vec![point(9 * S), point(8 * S)]).unwrap();
    assert_eq!((first.lines.iter().map(|l| l.0).collect::<Vec<_>>(), first.moved), (vec![8 * S, 9 * S], 0), "sorted within a call");

    // As late as is allowed, one more, ahead of now, and too far ahead.
    let late = placed(&first.after, 10 * S, vec![point(9 * S - LATE_NS)]).unwrap();
    assert_eq!(values(&late), [json!({"t": 9 * S, "kind": "point", "title": "x", "at": 7 * S})]);
    assert_eq!(late.moved, 1);
    let e = placed(&first.after, 10 * S, vec![point(9 * S), point(9 * S - LATE_NS - 1)]).unwrap_err();
    assert!(e.contains("`rows[1]`") && e.contains(&(9 * S).to_string()) && e.contains("open: true"), "{e}");
    let ahead = placed(&first.after, 10 * S, vec![point(10 * S + EARLY_NS)]).unwrap();
    assert_eq!((ahead.lines[0].0, &values(&ahead)[0]["at"]), (10 * S, &json!(11 * S)), "no row is after the recording's now");
    assert!(placed(&first.after, 10 * S, vec![point(10 * S + EARLY_NS + 1)]).unwrap_err().contains("after the recording's now"));
    let huge = json!({"kind": "point", "title": "x", "t_ns": u64::MAX});
    assert!(placed(&first.after, 10 * S, vec![huge]).unwrap_err().contains("after the recording's now"));
}

#[test]
fn an_open_span_is_closed_once_and_by_its_own_end() {
    let open = |id: &str| json!({"kind": "span", "title": "x", "id": id, "open": true});
    let end = |id: &str| json!({"kind": "end", "id": id});
    let l = placed(&Ledger::default(), 5, vec![open("a")]).unwrap().after;
    assert!(placed(&l, 6, vec![open("a")]).unwrap_err().contains("open already"));
    assert!(placed(&l, 6, vec![end("b")]).unwrap_err().contains("no open span"));
    assert!(placed(&l, 6, vec![end("a"), end("a")]).unwrap_err().contains("`rows[1]`"));
    let l = placed(&l, 6, vec![end("a"), open("a")]).unwrap().after;
    assert!(placed(&l, 7, vec![end("a")]).is_ok(), "an id is free again once closed");
    let many: Vec<Value> = (0..=MAX_OPEN).map(|i| open(&i.to_string())).collect();
    assert!(placed(&Ledger::default(), 6, many[1..].to_vec()).is_ok());
    assert!(placed(&Ledger::default(), 6, many).unwrap_err().contains("1024 spans"));
}

#[test]
fn a_track_has_a_most_of_rows_and_bytes() {
    let one = || vec![json!({"kind": "point", "title": "x"})];
    let len = placed(&Ledger::default(), 5, one()).unwrap().after.bytes;
    let at = |rows, bytes| placed(&Ledger { rows, bytes, ..Ledger::default() }, 5, one());
    assert!(at(MAX_TRACK_ROWS - 1, 0).is_ok() && at(MAX_TRACK_ROWS, 0).unwrap_err().contains("100000 rows"));
    assert!(at(0, MAX_TRACK_BYTES - len).is_ok() && at(0, MAX_TRACK_BYTES - len + 1).unwrap_err().contains("64 MiB"));
    let line = check(&json!({"kind": "point", "title": "x", "t_ns": 1}), Stamps::Recording, Place::Line(1));
    let rows = std::iter::repeat_with(|| line.clone());
    let e = arrange(rows, Stamps::Recording, &timeline(9)).unwrap_err();
    assert!(e.contains("100000 rows"), "an endless input ends at the limit: {e}");
}

#[test]
fn an_import_sorts_and_leaves_out_what_came_after_the_recording() {
    let point = |t: u64| json!({"kind": "point", "title": t.to_string(), "t_ns": t});
    let b = imported(&[point(30), point(0), point(10), point(10)], Stamps::Recording, &timeline(30)).unwrap();
    assert_eq!(b.lines.iter().map(|l| l.0).collect::<Vec<_>>(), [0, 10, 10, 30]);
    // As a live row ahead of now: at the end, with its own time; one later still doesn't refuse the others.
    let past = EARLY_NS as u64;
    let b =
        imported(&[point(32 + past), point(30 + past), point(31), point(30), point(u64::MAX)], Stamps::Recording, &timeline(30)).unwrap();
    let got: Vec<_> = values(&b).iter().map(|v| (v["t"].as_i64().unwrap(), v["at"].as_i64())).collect();
    assert_eq!(got, [(30, None), (30, Some(31)), (30, Some(30 + EARLY_NS))]);
    assert_eq!((b.moved, b.skipped, b.after.rows), (2, 2, 3));
    // A span whose end came after the recording: it stays open.
    let rows =
        [json!({"kind": "span", "title": "x", "id": "a", "open": true, "t_ns": 3}), json!({"kind": "end", "id": "a", "t_ns": 32 + past})];
    let b = imported(&rows, Stamps::Recording, &timeline(30)).unwrap();
    assert_eq!((b.after.rows, b.skipped), (1, 1));
    assert!(imported(&[json!({"kind": "point", "title": "x"})], Stamps::Recording, &timeline(30)).unwrap_err().contains("no `t_ns`"));
    let e = imported(&[json!({"kind": "end", "id": "a", "t_ns": 1})], Stamps::Recording, &timeline(30)).unwrap_err();
    assert!(e.contains("`rows[0]`") && e.contains("no open span"), "{e}");
}

/// In time order and without times moved, an import writes the bytes a live track has.
#[test]
fn an_import_writes_what_live_calls_write() {
    let rows = [
        json!({"t_ns": 1, "kind": "span", "id": "a", "title": "s", "open": true}),
        json!({"t_ns": 2, "kind": "call", "title": "c", "d_ns": 900, "args": {"k": "v"}, "secret": ["/args/k"]}),
        json!({"t_ns": 5, "kind": "end", "id": "a", "ok": true}),
    ];
    let first = placed(&Ledger::default(), 5, rows[..2].to_vec()).unwrap();
    let second = placed(&first.after, 6, rows[2..].to_vec()).unwrap();
    let whole = imported(&rows, Stamps::Recording, &timeline(5)).unwrap();
    assert_eq!(whole.lines, [first.lines, second.lines].concat());
    assert_eq!(whole.after, second.after);
}

#[test]
fn wall_times_go_through_the_recordings_clock() {
    let at = |ms: u64| json!({"kind": "span", "title": "x", "t_ms": ms, "d_ms": 2});
    let start = 1_700_000_000_000;
    let b = imported(&[at(start + 3), at(start)], Stamps::UnixMs, &timeline(5_000_000)).unwrap();
    // The recording began 0.4 ms into its first millisecond.
    assert_eq!(b.lines.iter().map(|l| l.0).collect::<Vec<_>>(), [0, 2_600_000]);
    assert_eq!(values(&b)[0]["d"], 2_000_000);
    assert!(imported(&[at(start - 1)], Stamps::UnixMs, &timeline(5_000_000)).unwrap_err().contains("before the recording's start"));
    let b = imported(&[at(start + 6)], Stamps::UnixMs, &timeline(5_000_000)).unwrap();
    assert_eq!((b.lines[0].0, &values(&b)[0]["at"], b.moved), (5_000_000, &json!(5_600_000), 1));
    assert!(imported(&[at(u64::MAX)], Stamps::UnixMs, &timeline(5_000_000)).unwrap_err().contains("too large"));
    let e = imported(&[json!({"kind": "point", "title": "x", "t_ns": 3})], Stamps::UnixMs, &timeline(5)).unwrap_err();
    assert!(e.contains("is `t_ms`"), "{e}");
    let unknown = Timeline { map: ClockMap::default(), ..timeline(5) };
    assert!(imported(&[at(start)], Stamps::UnixMs, &unknown).unwrap_err().contains("clock is unknown"));

    // The wall clock was set back 3 ms between a span's start and its end.
    let mut on = timeline(9_000_000);
    on.map.add_snapshot(Snapshot { mono_ns: 500 + 4_600_000, unix_ns: 1_700_000_000_000_000_000 + 2_000_000 });
    let rows = [
        json!({"kind": "span", "title": "x", "id": "a", "open": true, "t_ms": start + 4}),
        json!({"kind": "end", "id": "a", "t_ms": start + 3}),
    ];
    let b = imported(&rows, Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines.iter().map(|l| l.0).collect::<Vec<_>>(), b.ambiguous), (vec![6_600_000, 6_600_000], 0));
}

/// The wall clock was set back 4 s, 10 s in: 6 s to 10 s of it happened twice.
#[test]
fn a_wall_time_that_happened_twice_is_the_later_one_and_is_counted() {
    let start = 1_700_000_000_000u64;
    let read = |mono_s: u64, unix_s: u64| Snapshot { mono_ns: mono_s * S as u64, unix_ns: (start / 1000 + unix_s) * S as u64 };
    let mut on = Timeline { map: ClockMap::new(read(0, 0)), origin_mono_ns: 0, end_ns: 20 * S as u64 };
    on.map.add_snapshot(read(10, 6));
    let at = |s: u64| json!({"kind": "point", "title": "x", "t_ms": start + s * 1000});
    let b = imported(&[at(5), at(8), at(11)], Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines.iter().map(|l| l.0 / S).collect::<Vec<_>>(), b.ambiguous), (vec![5, 12, 15], 1));
    // Its second time is after a recording that ended at 11 s: it was the first.
    let short = Timeline { end_ns: 11 * S as u64, ..on.clone() };
    let b = imported(&[at(8)], Stamps::UnixMs, &short).unwrap();
    assert_eq!((b.lines[0].0 / S, b.ambiguous, b.moved), (8, 0, 0));
    // A span from 9 s, before the clock was set back, to the second 7 s: neither time refuses it.
    let rows = [
        json!({"kind": "span", "title": "x", "id": "a", "open": true, "t_ms": start + 9_000}),
        json!({"kind": "end", "id": "a", "t_ms": start + 7_000}),
    ];
    let b = imported(&rows, Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines.iter().map(|l| l.0 / S).collect::<Vec<_>>(), b.ambiguous), (vec![13, 13], 2));
}

/// The host slept for an hour, 10 s in, and the recorder saw it 1 s after it woke.
#[test]
fn a_wall_time_from_before_the_sleep_was_seen_is_not_an_hour_late() {
    let start = 1_700_000_000_000u64;
    let read = |mono_s: u64, unix_s: u64| Snapshot { mono_ns: mono_s * S as u64, unix_ns: (start / 1000 + unix_s) * S as u64 };
    let mut on = Timeline { map: ClockMap::new(read(0, 0)), origin_mono_ns: 0, end_ns: 20 * S as u64 };
    on.map.add_snapshot(read(11, 3611));
    let at = |s: u64| json!({"kind": "point", "title": "x", "t_ms": start + s * 1000});
    let b = imported(&[at(9), at(3610), at(3615)], Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines.iter().map(|l| l.0 / S).collect::<Vec<_>>(), b.skipped, b.ambiguous), (vec![9, 11, 15], 0, 0));
    assert_eq!(b.jumped, 1, "the one from the hour nobody saw");
    // Its first moment too, however little that is past the last time known.
    let b = imported(&[json!({"kind": "point", "title": "x", "t_ms": start + 11_001})], Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines[0].0 / S, b.jumped), (11, 1));
}

/// Two readings that disagree by a few milliseconds are a clock being trimmed: nothing jumped.
#[test]
fn a_trimmed_clock_is_no_jump() {
    let start = 1_700_000_000_000u64;
    let read = |mono_ms: u64, unix_ms: u64| Snapshot { mono_ns: mono_ms * 1_000_000, unix_ns: (start + unix_ms) * 1_000_000 };
    let mut on = Timeline { map: ClockMap::new(read(0, 0)), origin_mono_ns: 0, end_ns: 20 * S as u64 };
    on.map.add_snapshot(read(10_000, 10_020));
    let b = imported(&[json!({"kind": "point", "title": "x", "t_ms": start + 10_010})], Stamps::UnixMs, &on).unwrap();
    assert_eq!((b.lines[0].0, b.jumped, b.moved), (10 * S, 0, 0));
}

/// A JSON reader keeps the last of two `secret` lists, and the first one's value would be written.
#[test]
fn a_line_with_a_field_twice_is_refused_and_no_value_is_quoted() {
    let read = |line: &str| check_lines(line.as_bytes(), Stamps::Recording).next().unwrap();
    for line in [
        r#"{"kind":"call","title":"x","t_ns":1,"args":{"pin":"hunter2","n":1},"secret":["/args/pin"],"secret":["/args/n"]}"#,
        r#"{"kind":"call","title":"x","t_ns":1,"args":{"pin":"hunter2"},"\u0073ecret":["/args/pin"],"secret":null}"#,
        r#"{"kind":"point","title":"hunter2","title":"x","t_ns":1}"#,
        r#"{"kind":"call","title":"x","t_ns":1,"args":[{"pin":"hunter2","pin":"1"}],"secret":["/args/0/pin"]}"#,
    ] {
        let e = read(line).unwrap_err();
        assert!(e.starts_with("line 1: ") && e.contains("twice") && !e.contains("hunter2"), "{e}");
    }
    assert!(read(r#"{"kind":"call","title":"x","t_ns":1,"args":{"pin":"1"},"secret":["/args/pin"]}"#).is_ok());
}

#[test]
fn a_field_twice_is_found_at_any_depth_and_the_same_name_elsewhere_is_not_one() {
    for twice in
        [r#"{"a":1,"a":1}"#, r#"[1,{"a":[{"b":{"c":null,"\u0063":2.5}}]}]"#, r#"{"":true,"":"x"}"#, "{", "[1] [2]", &"[".repeat(200)]
    {
        assert!(names_twice(twice.as_bytes()), "{twice}");
    }
    for once in [r#"{"a":{"a":[{"a":1},{"a":-1}]},"b":18446744073709551615}"#, "3", "[]"] {
        assert!(!names_twice(once.as_bytes()), "{once}");
    }
}

#[test]
fn typed_rows_are_a_list_or_one_a_line() {
    let two = vec![json!({"kind": "point", "title": "a"}), json!({"kind": "point", "title": "b"})];
    assert_eq!(rows_of(json!(two).to_string().as_bytes()).unwrap(), two);
    assert_eq!(rows_of(format!("{}\n\n{}\n", two[0], two[1]).as_bytes()).unwrap(), two);
    assert_eq!(rows_of(b" \n").unwrap(), Vec::<Value>::new());
    let row = r#"{"title":"hunter2","secret":["/title"],"secret":[]}"#;
    for (bad, says) in
        [(format!("[{row}]"), "twice"), (row.to_owned(), "line 1: it has a field twice"), ("{}\nhunter2".into(), "line 2 isn't")]
    {
        let e = rows_of(bad.as_bytes()).unwrap_err();
        assert!(e.contains(says) && !e.contains("hunter2"), "{e}");
    }
}

#[test]
fn the_lines_of_a_file_are_named_from_one() {
    let read = |b: &[u8]| check_lines(b, Stamps::Recording).collect::<Result<Vec<_>, _>>();
    let ok = br#"{"kind":"point","title":"x","t_ns":1}"#;
    assert_eq!(read(&[b"\xef\xbb\xbf", &ok[..], b"\r\n\r\n  \n", &ok[..]].concat()).unwrap().len(), 2);
    for bad in [&b"\xff\xfe"[..], b"{\"kind\":\"point\",\"title\":\"\xff\",\"t_ns\":1}", b"{\"kind\":", b"{} {}", &b"[".repeat(5000)] {
        let e = read(&[&ok[..], b"\n\n", bad].concat()).unwrap_err();
        assert!(e.starts_with("line 3 "), "{e}");
    }
    assert!(read(&[&ok[..], b"\n[1]"].concat()).unwrap_err().starts_with("line 2: a row is"));
}

#[test]
fn a_batch_is_remembered_by_its_rows_and_the_oldest_goes_first() {
    let (a, b) = (measure(&[json!({"x": 1, "y": 2})]), measure(&[json!({"x": 1, "y": 3})]));
    assert_eq!((a.0, a.1 == b.1), (br#"[{"x":1,"y":2}]"#.len() as u64, false));
    let mut kept = Batches::default();
    kept.note("one", a.1, json!(1));
    assert_eq!(kept.seen("one", a.1).unwrap(), Some(&json!(1)));
    assert!(kept.seen("one", b.1).unwrap_err().contains("other rows"));
    assert_eq!(kept.seen("two", a.1).unwrap(), None);
    (0..MAX_BATCHES).for_each(|i| kept.note(&i.to_string(), 0, json!(i)));
    assert_eq!((kept.seen("one", a.1).unwrap(), kept.seen("0", 0).unwrap()), (None, Some(&json!(0))));
}

#[test]
fn a_reader_joins_ends_and_keeps_what_it_does_not_know() {
    let rows = [
        json!({"t": 1, "kind": "span", "id": "a", "title": "outer", "open": true}),
        json!({"t": 2, "kind": "call", "id": "c", "title": "tap", "open": true, "args": 1}),
        json!({"t": 5, "at": 4, "kind": "end", "id": "c", "ok": false, "error": "e", "result": REDACTED, "redacted": ["/result"]}),
        json!({"t": 6, "kind": "end", "id": "never-seen"}),
        json!({"t": 7, "kind": "hologram", "depth": 3}),
        json!({"t": 8, "kind": "span", "title": "past the end", "d": i64::MAX}),
        json!({"t": 9, "kind": "span", "title": "damaged", "d": -4}),
    ];
    let rows: Vec<ClientRow> = rows.iter().map(|v| serde_json::from_value(v.clone()).unwrap()).collect();
    assert_eq!(serde_json::to_value(&rows[4]).unwrap(), json!({"t": 7, "kind": "hologram", "depth": 3}));
    let joined = join(rows, 20);
    let spans: Vec<_> = joined.iter().map(|j| (j.t, j.end, j.unclosed)).collect();
    assert_eq!(spans, [(1, Some(20), true), (2, Some(4), false), (7, None, false), (8, Some(20), false), (9, Some(9), false)]);
    let call = &joined[1].row;
    assert_eq!((call.open, call.d_ns, call.ok, call.error.as_deref()), (false, Some(2), Some(false), Some("e")));
    assert_eq!((&call.args, &call.redacted), (&Some(json!(1)), &vec!["/result".to_owned()]));
}

#[test]
fn a_cut_keeps_what_overlaps_it_and_an_open_span_with_its_end() {
    let rows = [
        json!({"t": 1, "kind": "span", "id": "a", "title": "ends in it", "open": true}),
        json!({"t": 2, "kind": "span", "id": "b", "title": "ends before it", "open": true}),
        json!({"t": 3, "kind": "span", "title": "reaches into it", "d": 20}),
        json!({"t": 3, "kind": "point", "title": "before it"}),
        json!({"t": 4, "kind": "end", "id": "b"}),
        json!({"t": 5, "kind": "span", "id": "b", "title": "the id again, never closed", "open": true}),
        json!({"t": 9, "kind": "call", "id": "c", "title": "ends after it", "open": true}),
        json!({"t": 11, "at": 8, "kind": "point", "title": "written late"}),
        json!({"t": 12, "kind": "end", "id": "a"}),
        json!({"t": 13, "kind": "end", "id": "nobody's"}),
        json!({"t": 20, "kind": "point", "title": "at its end"}),
        json!({"t": 21, "kind": "call", "id": "d", "title": "after it", "open": true}),
        json!({"t": 30, "kind": "end", "id": "c"}),
        json!({"kind": "point", "title": "no time"}),
    ];
    let kept: Vec<usize> = overlapping(&rows, 10, 20).iter().enumerate().filter(|(_, k)| **k).map(|(i, _)| i).collect();
    assert_eq!(kept, [0, 2, 5, 6, 8, 9, 12]);
}

#[test]
fn a_joined_span_keeps_the_data_of_both_its_rows() {
    let row = |v: Value| serde_json::from_value::<ClientRow>(v).unwrap();
    let rows = |first: Value| {
        let mut open = json!({"t": 1, "kind": "call", "id": "c", "title": "x", "open": true});
        open.as_object_mut().unwrap().extend(first.as_object().unwrap().clone());
        let joined = join([row(open), row(json!({"t": 5, "kind": "end", "id": "c", "data": {"n": 2}}))], 9);
        (joined[0].row.data.clone(), joined[0].end_data.clone())
    };
    assert_eq!(rows(json!({"data": {"n": 1}})), (Some(json!({"n": 1})), Some(json!({"n": 2}))));
    assert_eq!(rows(json!({})), (Some(json!({"n": 2})), None));
}
