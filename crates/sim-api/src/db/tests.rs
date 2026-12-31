use std::path::Path;

use serde_json::{Value, json};
use sim_core::platform::Platform;

use super::*;
use crate::prefs::plist::{Plist, encode};

/// What `sqlite3 -safe -quote -header` (3.37) printed for two statements and an empty one, each
/// followed by the set-end statement, over a table with a text holding a newline and quotes, a
/// blob, a duplicate column name and nulls; captured, not written by hand.
const TWO_SETS: &str = "'id','name','name','b','r'\n\
2,'it''s \"q\"','it''s \"q\"',X'00ff10',2.0\n\
3,'a\nb','a\nb',NULL,NULL\n\
'simee_set_end'\n1\n\
'simee_set_end'\n1\n\
'one'\n1\n\
'simee_set_end'\n1\n";

#[test]
fn quote_output_reads_as_ordered_sets() {
    let sets = parse_sets(TWO_SETS).expect("sets");
    assert_eq!(sets.len(), 2, "the empty statement is no set: {sets:?}");
    assert_eq!(sets[0].columns, ["id", "name", "name", "b", "r"]);
    assert_eq!(
        sets[0].rows,
        vec![
            vec![json!(2), json!("it's \"q\""), json!("it's \"q\""), json!({"base64": "AP8Q"}), json!(2.0)],
            vec![json!(3), json!("a\nb"), json!("a\nb"), Value::Null, Value::Null],
        ]
    );
    assert_eq!(sets[1], Set { columns: vec!["one".into()], rows: vec![vec![json!(1)]] });
    // Cut by `head` mid-set: no set-end.
    let cut = parse_sets("'a'\n1\n2\n").expect("cut");
    assert_eq!(cut[0].rows.len(), 2);
    // No rows: sqlite3 prints nothing at all.
    assert_eq!(parse_sets(""), Ok(Vec::new()));
    // An infinite real, as SQLite prints it, the biggest integer, a real and an empty blob and text.
    let odd = parse_sets("'inf','ninf','big','r','b','t'\nInf,-Inf,9223372036854775807,0.10000000000000000555,X'',''\n").expect("odd");
    assert_eq!(odd[0].rows[0], vec![json!("Infinity"), json!("-Infinity"), json!(i64::MAX), json!(0.1), json!({"base64": ""}), json!("")]);
    // A row the output cap cut mid-way ends the reading with the whole rows before it.
    for cut in ["'a'\n1\n2", "'a'\n1\n'tex", "'a'\n1\nX'00"] {
        assert_eq!(parse_sets(cut).expect("cut")[0].rows, vec![vec![json!(1)]], "{cut}");
    }
    assert!(parse_sets("Error: no such table\n").expect_err("an error").contains("can't read sqlite3's row"));
    assert!(parse_sets("1\n").expect_err("an error").contains("not a result header"));
    // macOS's own sqlite3 prints blobs with a lowercase `x` (#4288).
    assert_eq!(
        parse_sets("'b'\nx'00ff10'\nx''\n").expect("lowercase")[0].rows,
        parse_sets("'b'\nX'00ff10'\nX''\n").expect("upper")[0].rows
    );
    assert!(parse_sets("'a'\nX'0g'\n").expect_err("an error").contains("isn't hex"));
}

/// #4202: SQLite's `-json` printed a blob as a string (its bytes unescaped), so `00 ff 10` read as
/// `"\u0000ÿ\u0010"` on macOS and with a replacement character on Android. A blob is the same
/// `{base64}` on both platforms, and a text that looks like one stays text.
#[test]
fn a_blob_is_tagged_and_text_stays_text() {
    let sets = parse_sets("'b','t','n'\nX'00ff10','00ff10',X'414243'\n").expect("sets");
    assert_eq!(sets[0].rows[0], vec![json!({"base64": "AP8Q"}), json!("00ff10"), json!({"base64": "QUJD"})]);
    let answer = query_result(sets, 10);
    assert_eq!(answer["rows"][0][0], json!({"base64": "AP8Q"}));
    // What a query answers is what a parameter takes back.
    assert_eq!(literal(&answer["rows"][0][0]), Ok("X'00FF10'".into()));
}

#[test]
fn parameters_bind_as_literals_in_one_argument() {
    assert_eq!(
        bound(Some(&json!({"1": 5, "name": "it's", "@at": null, "$d": 1.5, ":b": true, "?2": {"base64": "AP9B"}}))),
        Ok(vec![
            ("$d".into(), "1.5".into()),
            ("?1".into(), "5".into()),
            (":b".into(), "1".into()),
            ("?2".into(), "X'00FF41'".into()),
            ("@at".into(), "NULL".into()),
            (":name".into(), "'it''s'".into()),
        ])
    );
    assert_eq!(bound(None), Ok(Vec::new()));
    assert_eq!(literal(&json!(2.0)), Ok("2.0".into()));
    assert_eq!(literal(&json!(1e300)), Ok("1e300".into()));
    for bad in [json!({"a b": 1}), json!({"?x": 1}), json!({"?0": 1}), json!({"": 1}), json!({"n;x": 1})] {
        assert!(bound(Some(&bad)).expect_err("an error").contains("isn't a parameter name"), "{bad}");
    }
    assert!(bound(Some(&json!([1, 2]))).expect_err("an error").contains("must be an object"));
    assert!(literal(&json!([1])).is_err() && literal(&json!({"hex": "00"})).is_err());
    assert!(literal(&json!("a\0b")).expect_err("an error").contains("base64"));
    assert!(literal(&json!(u64::MAX)).expect_err("an error").contains("64-bit"));
    // Backslashes, quotes and line breaks escaped for sqlite3's own argument reader.
    assert_eq!(parameter_command(":t", "'a\"b\\c\nd\re\tf'"), ".parameter set :t \"'a\\\"b\\\\c\\nd\\re\\tf'\"");
}

fn read_plan() -> Plan {
    Plan { sql: vec!["SELECT 1".into()], params: vec![(":n".into(), "5".into())], write: false, head: Some(11), snapshot: None }
}

#[test]
fn reads_are_read_only_and_writes_are_not() {
    let args = sqlite_args(&read_plan(), "./db");
    assert_eq!(
        args,
        [
            "-safe",
            "-bail",
            "-quote",
            "-header",
            "-readonly",
            "-cmd",
            ".timeout 5000",
            "-cmd",
            ".parameter set :n \"5\"",
            "./db",
            "PRAGMA query_only=1",
            "SELECT 1",
            "SELECT 1 AS simee_set_end"
        ]
    );
    // From SQLite 3.54, `-bail` with an SQL `-cmd` skips every SQL argument (#1713): each `-cmd` is
    // a dot-command.
    for plan in [read_plan(), Plan { write: true, ..read_plan() }, Plan { snapshot: Some("t".into()), ..read_plan() }] {
        let args = sqlite_args(&plan, "./db");
        let cmds: Vec<&String> = args.windows(2).filter(|w| w[0] == "-cmd").map(|w| &w[1]).collect();
        assert!(cmds.iter().all(|c| c.starts_with('.')), "{cmds:?}");
    }
    // A snapshot's copy is opened for writing so SQLite can rebuild its -shm, but still query-only.
    let snap = sqlite_args(&Plan { snapshot: Some("t".into()), ..read_plan() }, "./db");
    assert!(!snap.contains(&"-readonly".to_owned()) && snap.contains(&"PRAGMA query_only=1".to_owned()));
    let write = sqlite_args(&Plan { write: true, head: None, ..read_plan() }, "./db");
    assert!(!write.contains(&"-readonly".to_owned()) && !write.contains(&"PRAGMA query_only=1".to_owned()));
    assert!(write.starts_with(&["-safe".into(), "-bail".into(), "-quote".into(), "-header".into()]));
}

/// The Android listing runs under toybox on the device and, in the tests, the host's `sh`: every
/// size it reads takes `stat -c` (toybox, GNU) and else BSD's `stat -f` (macOS) (#1713).
#[test]
fn the_android_listing_reads_sizes_with_any_stat() {
    assert!(ANDROID_LIST.contains(r#"sz() { stat -c %s "$1" 2>/dev/null || stat -f %z "$1"; }"#), "{ANDROID_LIST}");
    let body = ANDROID_LIST.split_once('\n').map_or("", |(_, rest)| rest);
    assert!(!body.contains("stat "), "every size goes through sz: {body}");
}

#[test]
fn the_script_guards_the_path_and_keeps_the_exit_status() {
    let s = script(&read_plan(), "databases/a b.db");
    assert!(s.starts_with("f='./databases/a b.db'\n"), "{s}");
    assert!(s.contains("realpath") && s.contains("command -v sqlite3"), "{s}");
    assert!(s.contains("{ sqlite3 '-safe' '-bail' '-quote' '-header' '-readonly'"), "{s}");
    assert!(
        s.contains("\"$f\" 'PRAGMA query_only=1' 'SELECT 1' 'SELECT 1 AS simee_set_end'; echo \"simee-exit:$?\" >&2; } | head -c 11\n"),
        "{s}"
    );
    assert!(!s.contains("cp \"$f\""), "no snapshot unless asked");
    let snap = script(&Plan { snapshot: Some("cache/.simee-db-x".into()), ..read_plan() }, "a.db");
    assert!(snap.contains("t='cache/.simee-db-x'\n") && snap.contains("[ \"$i\" -ge 5 ]") && snap.contains("f=\"$t/db\""), "{snap}");
    let write = script(&Plan { write: true, head: None, ..read_plan() }, "a.db");
    assert!(!write.contains("| head"), "{write}");
}

fn ran(stdout: &str, stderr: &str, code: i32) -> Ran {
    Ran { stdout: stdout.into(), stderr: stderr.into(), code: Some(code), truncated: false }
}

#[test]
fn outcomes_name_what_went_wrong() {
    assert_eq!(outcome(&ran("'a'\n1\n", "simee-exit:0\n", 0), Some(3)), Ok(()));
    // `head` kept its lines and closed the pipe: sqlite3 died of SIGPIPE.
    assert_eq!(outcome(&ran("'a'\n1\n2\n", "simee-exit:141\n", 0), Some(3)), Ok(()));
    assert_eq!(outcome(&ran("", "simee-exit:141\n", 0), Some(2)), Err("sqlite3 exited with status 141".into()));
    assert_eq!(
        outcome(&ran("", "Error: in prepare, no such table: nope\nsimee-exit:1\n", 0), None),
        Err("sqlite3: no such table: nope".into())
    );
    assert_eq!(
        outcome(&ran("", "Error: stepping, attempt to write a readonly database (8)\nsimee-exit:8\n", 0), None),
        Err("sqlite3: attempt to write a readonly database (8)".into())
    );
    assert_eq!(
        outcome(&ran("", "line 0: cannot run ATTACH in safe mode\nsimee-exit:1\n", 0), None),
        Err("sqlite3: line 0: cannot run ATTACH in safe mode".into())
    );
    assert!(
        outcome(&ran("", "sqlite3: Error: unknown option: -safe\nUse -help for a list of options.\nsimee-exit:1\n", 0), None)
            .expect_err("an error")
            .contains("too old")
    );
    assert_eq!(outcome(&ran("", "simee: no such database: a.db\n", 2), None), Err("no such database: a.db".into()));
    assert_eq!(outcome(&ran("", "simee: path escapes the container\n", 3), None), Err("path escapes the container".into()));
    assert!(outcome(&Ran { truncated: true, ..ran("", "simee-exit:0\n", 0) }, None).expect_err("an error").contains("16 MiB"));
    assert_eq!(outcome(&ran("", "", 1), None), Err("the database script failed (status Some(1))".into()));
}

#[test]
fn run_as_refusals_say_why() {
    assert_eq!(run_as_refusal("a.b", "simee-exit:0\n"), Ok(()));
    assert!(run_as_refusal("a.b", "run-as: package not debuggable: a.b\n").expect_err("an error").contains("isn't debuggable"));
    assert!(run_as_refusal("a.b", "run-as: unknown package: a.b\n").expect_err("an error").contains("isn't installed"));
}

#[test]
fn tables_group_columns_under_their_table() {
    let set = Set {
        columns: ["type", "name", "sql", "column_name", "column_type", "not_null", "default_value", "pk"].map(String::from).to_vec(),
        rows: vec![
            vec![
                json!("table"),
                json!("note"),
                json!("CREATE TABLE note(id INTEGER PRIMARY KEY, body TEXT NOT NULL DEFAULT '')"),
                json!("id"),
                json!("INTEGER"),
                json!(0),
                Value::Null,
                json!(1),
            ],
            vec![
                json!("table"),
                json!("note"),
                json!("CREATE TABLE note(id INTEGER PRIMARY KEY, body TEXT NOT NULL DEFAULT '')"),
                json!("body"),
                json!("TEXT"),
                json!(1),
                json!("''"),
                json!(0),
            ],
            vec![
                json!("view"),
                json!("v"),
                json!("CREATE VIEW v AS SELECT 1"),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ],
        ],
    };
    assert_eq!(
        tables(set),
        vec![
            json!({"name": "note", "type": "table", "sql": "CREATE TABLE note(id INTEGER PRIMARY KEY, body TEXT NOT NULL DEFAULT '')",
                "columns": [{"name": "id", "type": "INTEGER", "not_null": false, "default": null, "pk": 1},
                    {"name": "body", "type": "TEXT", "not_null": true, "default": "''", "pk": 0}]}),
            json!({"name": "v", "type": "view", "sql": "CREATE VIEW v AS SELECT 1", "columns": []}),
        ]
    );
}

#[test]
fn results_keep_the_limit_and_say_what_was_done() {
    let sets = parse_sets("'a'\n1\n2\n3\n").expect("sets");
    assert_eq!(query_result(sets, 2), json!({"columns": ["a"], "rows": [[1], [2]], "row_count": 2, "truncated": true}));
    let two = query_result(parse_sets(TWO_SETS).expect("sets"), 10);
    assert_eq!((two["row_count"].clone(), two["other_sets"].clone(), two["truncated"].clone()), (json!(2), json!(1), json!(false)));
    assert_eq!(query_result(Vec::new(), 5), json!({"columns": [], "rows": [], "row_count": 0, "truncated": false}));

    let sets =
        parse_sets(&format!("'simee_before'\n2\n{end}'id'\n4\n{end}'simee_after'\n3\n{end}", end = "'simee_set_end'\n1\n")).expect("sets");
    let out = exec_result(Platform::Android, sets, 10, AppState::Untouched { running: Some(true) });
    assert_eq!(
        (&out["changes"], &out["rows"], &out["app"], &out["running"], &out["through"]),
        (&json!(1), &json!([[4]]), &json!("untouched"), &json!(true), &json!("sqlite_locking"))
    );
    assert!(out["note"].as_str().is_some_and(|n| n.contains("stop_app")));
    let stopped = exec_result(
        Platform::Android,
        parse_sets("'simee_before'\n0\n'simee_set_end'\n1\n'simee_after'\n0\n'simee_set_end'\n1\n").expect("s"),
        10,
        AppState::Stopped,
    );
    assert_eq!((&stopped["app"], &stopped["rows"], &stopped["running"]), (&json!("stopped"), &json!([]), &Value::Null));
    let ios = exec_result(Platform::Ios, Vec::new(), 10, AppState::Untouched { running: None });
    assert!(ios["changes"].is_null() && ios["note"].as_str().is_some_and(|n| n.contains("Core Data")));
}

/// #4202: an iOS `db_exec` said `running: null` while the app ran: the host asked nobody. The
/// caller reads the app's state and the host reports it.
#[test]
fn an_ios_write_reports_whether_the_app_was_running() {
    for running in [Some(true), Some(false), None] {
        let state = IosHost::new(PathBuf::from("/nonexistent")).with_running(running).before_write("com.example", false).expect("state");
        assert_eq!(state, AppState::Untouched { running });
        let out = exec_result(Platform::Ios, Vec::new(), 10, state);
        assert_eq!(out["running"], json!(running));
    }
}

#[test]
fn android_paths_stay_in_the_apps_data_directory() {
    let at = Located { container: "data/user/0/com.a".into(), rel: "databases/n.db".into() };
    assert_eq!(android_locate("com.a", "data/user/0/com.a/databases/n.db"), Ok(at.clone()));
    assert_eq!(android_locate("com.a", "/data/data/com.a//databases/n.db"), Ok(at));
    for bad in ["data/user/0/com.a/../com.b/x.db", "data/user/0/com.b/x.db", "data/user/0/com.a", "sdcard/x.db", "data/user/0/com.ab/x"] {
        assert!(android_locate("com.a", bad).expect_err("an error").contains("isn't in com.a's data directory"), "{bad}");
    }
    assert!(android_locate("com.a", "data/user/10/com.a/x.db").expect_err("an error").contains("another user's"));
    assert!(plain_rel("a/./b").is_err() && plain_rel("").is_err() && plain_rel("/").is_err());
    assert_eq!(plain_rel("a//b/"), Ok("a/b".into()));
}

#[test]
fn the_android_listing_reads_as_paths_the_file_methods_take() {
    let out = "8192|32992|./databases/notes.db\n4096|-|./files/raw.sqlite\nnoise\n12|-|./a/../b\n";
    assert_eq!(
        parse_android_list(out, "data/user/0/com.a"),
        vec![
            DbFile { path: "data/user/0/com.a/databases/notes.db".into(), container: "data".into(), bytes: 8192, wal_bytes: Some(32992) },
            DbFile { path: "data/user/0/com.a/files/raw.sqlite".into(), container: "data".into(), bytes: 4096, wal_bytes: None },
        ]
    );
}

/// A target whose `run` answers what it is given and records the scripts.
struct Fake {
    platform: Platform,
    answers: Vec<Ran>,
    scripts: Vec<String>,
    writes: Vec<bool>,
}

impl Fake {
    fn new(platform: Platform, answers: Vec<Ran>) -> Fake {
        Fake { platform, answers, scripts: Vec::new(), writes: Vec::new() }
    }
}

impl Target for Fake {
    fn platform(&self) -> Platform {
        self.platform
    }
    fn list(&mut self, _: &str) -> Result<Vec<DbFile>, String> {
        Ok(vec![DbFile { path: "data/user/0/com.a/databases/n.db".into(), container: "data".into(), bytes: 1, wal_bytes: None }])
    }
    fn locate(&mut self, app: &str, path: &str) -> Result<Located, String> {
        android_locate(app, path)
    }
    fn run(&mut self, _: &str, _: &Located, script: &str) -> Result<Ran, String> {
        self.scripts.push(script.to_owned());
        Ok(if self.answers.is_empty() { Ran::default() } else { self.answers.remove(0) })
    }
    fn snapshot_dir(&mut self) -> Result<String, String> {
        Ok("cache/.simee-db-test".into())
    }
    fn before_write(&mut self, _: &str, stop: bool) -> Result<AppState, String> {
        self.writes.push(stop);
        Ok(if stop { AppState::Stopped } else { AppState::Untouched { running: Some(false) } })
    }
}

#[test]
fn every_parameter_is_checked_before_anything_runs() {
    let mut f = Fake::new(Platform::Android, Vec::new());
    let base = json!({"bundle_id": "com.a", "path": "data/user/0/com.a/databases/n.db", "sql": "SELECT 1"});
    let with = |extra: Value| {
        let mut p = base.clone();
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        p
    };
    for (method, p, want) in [
        ("db_query", with(json!({"limit": 0})), "`limit` must be a whole number from 1 to 10000"),
        ("db_query", with(json!({"limit": 10_001})), "`limit` must be a whole number from 1 to 10000"),
        ("db_query", with(json!({"sql": " .shell ls"})), "dot-commands"),
        ("db_query", with(json!({"sql": "  "})), "`sql` is empty"),
        ("db_query", with(json!({"params": [1]})), "must be an object"),
        ("db_query", with(json!({"if_changed": 5})), "`if_changed` must be a `token`"),
        ("db_query", with(json!({"if_changed": ""})), "`if_changed` must be a `token`"),
        ("db_exec", with(json!({"snapshot": true})), "`snapshot` is for reads"),
        ("db_query", with(json!({"path": "data/user/0/com.b/x.db"})), "isn't in com.a's data directory"),
        ("db_query", json!({"path": "x"}), "bundle_id"),
    ] {
        let err = answer(&mut f, method, &p).expect_err(method);
        assert!(err.contains(want), "{method} {p}: {err}");
    }
    let mut ios = Fake::new(Platform::Ios, Vec::new());
    assert!(answer(&mut ios, "db_exec", &with(json!({"stop_app": true}))).expect_err("an error").contains("`terminate` the app first"));
    assert!(f.scripts.is_empty() && f.writes.is_empty() && ios.writes.is_empty(), "nothing ran");
}

#[test]
fn the_methods_answer_through_a_target() {
    let p =
        json!({"bundle_id": "com.a", "path": "data/user/0/com.a/databases/n.db", "sql": "SELECT a FROM t", "limit": 1, "snapshot": true});
    let mut f = Fake::new(Platform::Android, vec![ran("'a'\n1\n2\n", "simee-exit:0\n", 0)]);
    assert_eq!(
        answer(&mut f, "db_query", &p),
        Ok(json!({"columns": ["a"], "rows": [[1]], "row_count": 1, "truncated": true, "token": null}))
    );
    assert!(f.scripts[0].contains("| head -c 8388608\n") && f.scripts[0].contains("t='cache/.simee-db-test'"), "{}", f.scripts[0]);

    assert_eq!(
        answer(&mut f, "db_list", &json!({"bundle_id": "com.a"})),
        Ok(json!([
            {"path": "data/user/0/com.a/databases/n.db", "name": "n.db", "container": "data", "bytes": 1, "wal_bytes": null,
             "readable": null, "empty": null}
        ]))
    );

    let mut f = Fake::new(
        Platform::Android,
        vec![ran("'simee_before'\n0\n'simee_set_end'\n1\n'simee_after'\n2\n'simee_set_end'\n1\n", "simee-exit:0\n", 0)],
    );
    let out = answer(
        &mut f,
        "db_exec",
        &json!({"bundle_id": "com.a", "path": "data/user/0/com.a/databases/n.db", "sql": "DELETE FROM t", "stop_app": true}),
    )
    .expect("exec");
    assert_eq!((&out["changes"], &out["app"]), (&json!(2), &json!("stopped")));
    assert_eq!(f.writes, [true]);
    assert!(
        f.scripts[0].contains(
            "'SELECT total_changes() AS simee_before' 'SELECT 1 AS simee_set_end' 'DELETE FROM t' 'SELECT 1 AS simee_set_end' \
             'SELECT total_changes() AS simee_after' 'SELECT 1 AS simee_set_end'"
        ) && !f.scripts[0].contains("-readonly"),
        "{}",
        f.scripts[0]
    );

    let mut f = Fake::new(Platform::Android, vec![ran("", "Error: in prepare, no such table: t\nsimee-exit:1\n", 0)]);
    assert_eq!(answer(&mut f, "db_tables", &p), Err("sqlite3: no such table: t".into()));
}

/// A `db_query` answer without its `token`, which a real file's times make different every run.
#[cfg(unix)]
fn untokened(mut v: Value) -> Value {
    let token = v.as_object_mut().and_then(|o| o.remove("token"));
    assert!(token.is_some_and(|t| t.as_str().is_some_and(|t| t.starts_with("v2-"))), "a token: {v}");
    v
}

/// The readings a script prints for a database whose WAL is `wal` bytes.
fn stamp_lines(wal: u64) -> String {
    format!(
        "simee-stamp:db 4096 7 2026-12-04 10:00:00.000000000 +0000\nsimee-stamp:wal {wal} 8 2026-12-04 10:00:0{}.000000000 +0000\n\
         simee-stamp:walhdr 123 32\n",
        wal % 10
    )
}

#[test]
fn the_script_stamps_a_read_before_sqlite3_opens_it_and_a_write_not_at_all() {
    assert!(STAMP.contains(&format!("{}db ", sim_core::db_stamp::STAMP_PREFIX)), "{STAMP}");
    // Readers write their read marks into the -shm past byte 96: only its 48-byte header is read.
    assert!(STAMP.contains(r#"head -c 48 "$f-shm""#) && STAMP.matches("-shm").count() == 2, "{STAMP}");
    assert!(STAMP.contains("'%s %i %y'") && STAMP.contains("'%z %i %Fm'"), "{STAMP}");
    let s = script(&Plan { snapshot: Some("t".into()), ..read_plan() }, "databases/n.db");
    let (stamp, copy, run) =
        (s.find("simee-stamp:db").expect("stamp"), s.find("cp \"$f\"").expect("copy"), s.find("{ sqlite3").expect("run"));
    assert!(stamp < copy && copy < run, "{s}");
    let write = script(&Plan { write: true, ..read_plan() }, "databases/n.db");
    assert!(!write.contains("simee-stamp"), "{write}");
    let only = stamp_script("databases/n.db");
    assert!(only.contains("simee-stamp:wal") && only.contains("realpath") && !only.contains("sqlite3"), "{only}");
}

#[test]
fn if_changed_answers_unchanged_from_the_stamp_alone_and_reads_when_it_moved() {
    let p = json!({"bundle_id": "com.a", "path": "data/user/0/com.a/databases/n.db", "sql": "SELECT count(*) AS n FROM t"});
    let rows = |n: u32| format!("'n'\n{n}\n");
    // A read answers the token its stamp makes.
    let mut f = Fake::new(Platform::Android, vec![ran(&rows(3), &format!("{}simee-exit:0\n", stamp_lines(1000)), 0)]);
    let first = answer(&mut f, "db_query", &p).expect("read");
    assert_eq!(first["rows"], json!([[3]]));
    let token = first["token"].as_str().expect("a token").to_owned();
    assert!(!f.scripts[0].is_empty() && f.scripts.len() == 1);

    // The same files: one stamp run, no sqlite3.
    let mut f = Fake::new(Platform::Android, vec![ran("", &stamp_lines(1000), 0)]);
    let again = with_key(&p, "if_changed", json!(token));
    assert_eq!(answer(&mut f, "db_query", &again), Ok(json!({"unchanged": true, "token": token})));
    assert_eq!(f.scripts.len(), 1);
    assert!(!f.scripts[0].contains("sqlite3"), "{}", f.scripts[0]);

    // The app committed (the WAL grew): the stamp, then the read, whose stamp is the new token.
    let mut f = Fake::new(
        Platform::Android,
        vec![ran("", &stamp_lines(5120), 0), ran(&rows(4), &format!("{}simee-exit:0\n", stamp_lines(5120)), 0)],
    );
    let moved = answer(&mut f, "db_query", &again).expect("read");
    assert_eq!(moved["rows"], json!([[4]]));
    assert!(moved["token"].as_str().is_some_and(|t| t != token), "{moved}");
    assert_eq!(f.scripts.len(), 2);

    // No readings (a system without `stat`): never unchanged, always read, no token.
    let mut f = Fake::new(Platform::Android, vec![ran("", "", 0), ran(&rows(4), "simee-exit:0\n", 0)]);
    let blind = answer(&mut f, "db_query", &again).expect("read");
    assert_eq!((&blind["rows"], &blind["token"]), (&json!([[4]]), &Value::Null));

    // A database that went away is an error, not unchanged.
    let mut f = Fake::new(Platform::Android, vec![ran("", "simee: no such database: databases/n.db\n", 2)]);
    assert_eq!(answer(&mut f, "db_query", &again), Err("no such database: databases/n.db".into()));
}

fn with_key(p: &Value, key: &str, value: Value) -> Value {
    let mut p = p.clone();
    p[key] = value;
    p
}

/// A fresh directory under the system's temp dir, removed on drop.
struct Dir(sim_core::scratch::Scratch);

impl Dir {
    fn new(tag: &str) -> Dir {
        Dir(sim_core::scratch::Scratch::new(&format!("simee-db-test-{tag}")))
    }
}

fn metadata(dir: &Path, id: &str) {
    std::fs::create_dir_all(dir).expect("container");
    let plist = encode(&Plist::Dict(vec![("MCMMetadataIdentifier".into(), Plist::String(id.into()))])).expect("plist");
    std::fs::write(dir.join(METADATA), plist).expect("metadata");
}

/// A device's data directory with `com.example.app`'s data container (a database in
/// `Library/Application Support`, a WAL beside it, a text file and a symlink out), its bundle
/// (entitled to `group.example`), that group's container (a database) and another app's.
fn ios_tree(data: &Path) {
    let app = data.join("Containers/Data/Application/AAAA");
    metadata(&app, "com.example.app");
    let support = app.join("Library/Application Support");
    std::fs::create_dir_all(&support).expect("support");
    let mut db = MAGIC.to_vec();
    db.extend([0u8; 84]);
    std::fs::write(support.join("Model.sqlite"), &db).expect("db");
    std::fs::write(support.join("Model.sqlite-wal"), b"wal").expect("wal");
    std::fs::write(support.join("Model.sqlite-shm"), b"shm").expect("shm");
    std::fs::write(app.join("Library/notes.txt"), b"SQLite format 2 but not").expect("txt");
    let group = data.join("Containers/Shared/AppGroup/GGGG");
    metadata(&group, "group.example");
    std::fs::write(group.join("shared.db"), &db).expect("group db");
    let other = data.join("Containers/Shared/AppGroup/HHHH");
    metadata(&other, "group.other");
    std::fs::write(other.join("other.db"), &db).expect("other db");
    let bundle = data.join("Containers/Bundle/Application/BBBB");
    metadata(&bundle, "com.example.app");
    let dot_app = bundle.join("Example.app");
    std::fs::create_dir_all(&dot_app).expect("app");
    let exe = b"\x00\x01<key>com.apple.security.application-groups</key>\n<array>\n<string>group.example</string>\n</array>";
    std::fs::write(dot_app.join("Example"), exe).expect("exe");
    #[cfg(unix)]
    std::os::unix::fs::symlink(other.join("other.db"), app.join("Library/escape.db")).expect("symlink");
}

/// Every path `db_list` reports is `/`-separated on every host, and `locate` takes it back to the
/// container and file it names: what `db_tables`, `db_query` and `db_exec` are given (#1711).
#[test]
fn a_listed_path_locates_back_to_its_container_on_every_host() {
    let dir = Dir::new("ios-roundtrip");
    ios_tree(&dir.0);
    let mut host = IosHost::new(dir.0.to_path_buf());
    let listed = host.list("com.example.app").expect("list");
    assert_eq!(listed.len(), 2);
    for db in listed {
        assert!(!db.path.contains('\\'), "{}", db.path);
        let at = host.locate("com.example.app", &db.path).unwrap_or_else(|e| panic!("{}: {e}", db.path));
        assert!(!at.container.contains('\\') && !at.rel.contains('\\'), "{at:?}");
        assert_eq!(format!("{}/{}", at.container, at.rel), db.path);
    }
    // Windows also takes the host's own separator, and names the database with `/`.
    #[cfg(windows)]
    assert_eq!(
        host.locate("com.example.app", "Containers\\Shared\\AppGroup\\GGGG\\shared.db"),
        Ok(Located { container: "Containers/Shared/AppGroup/GGGG".into(), rel: "shared.db".into() })
    );
}

#[test]
fn ios_lists_the_apps_and_its_groups_databases() {
    let dir = Dir::new("ios-list");
    ios_tree(&dir.0);
    let mut host = IosHost::new(dir.0.to_path_buf());
    assert_eq!(
        host.list("com.example.app"),
        Ok(vec![
            DbFile {
                path: "Containers/Data/Application/AAAA/Library/Application Support/Model.sqlite".into(),
                container: "data".into(),
                bytes: 100,
                wal_bytes: Some(3),
            },
            DbFile {
                path: "Containers/Shared/AppGroup/GGGG/shared.db".into(),
                container: "group.example".into(),
                bytes: 100,
                wal_bytes: None
            },
        ])
    );
    assert!(host.list("com.example.gone").expect_err("an error").contains("has no data container"));

    let at = host.locate("com.example.app", "/Containers/Shared/AppGroup/GGGG/shared.db").expect("group");
    assert_eq!(at, Located { container: "Containers/Shared/AppGroup/GGGG".into(), rel: "shared.db".into() });
    for (path, want) in [
        ("Containers/Shared/AppGroup/HHHH/other.db", "isn't in one of com.example.app's containers"),
        ("Containers/Data/Application/AAAA/../BBBB/x.db", "isn't a database path"),
        ("Containers/Data/Application/AAAA/Library/none.db", "no such database"),
    ] {
        let err = host.locate("com.example.app", path).expect_err(path);
        assert!(err.contains(want), "{path}: {err}");
    }
    #[cfg(unix)]
    assert_eq!(
        host.locate("com.example.app", "Containers/Data/Application/AAAA/Library/escape.db"),
        Err("path escapes the container".into())
    );
}

/// The host's `sqlite3`, when it has one new enough (`-json`, `-safe`).
#[cfg(unix)]
fn sqlite3() -> bool {
    let ok = Command::new("sqlite3")
        .args(["-safe", "-quote", "-header", ":memory:", "SELECT 1 AS a"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("SKIP: no sqlite3 with -quote and -safe on this host");
    }
    ok
}

#[cfg(unix)]
fn sql(db: &Path, sql: &str) {
    let out = Command::new("sqlite3").arg(db).arg(sql).output().expect("sqlite3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A connection held open in WAL mode with checkpoints off, so the rows it wrote are in the WAL.
#[cfg(unix)]
struct Writer(std::process::Child);

#[cfg(unix)]
impl Writer {
    fn open(db: &Path, statements: &str) -> Writer {
        use std::io::Write as _;
        let mut child = Command::new("sqlite3").arg(db).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("writer");
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "PRAGMA wal_autocheckpoint=0;\n{statements}\nSELECT 'ready';").expect("write");
        stdin.flush().expect("flush");
        // The pragmas print their values first.
        let lines = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.as_mut().expect("stdout")));
        assert!(lines.map_while(Result::ok).any(|l| l.trim() == "ready"), "the writer is ready");
        Writer(child)
    }

    /// Runs `statements` on the app's connection and waits until they're done.
    fn send(&mut self, statements: &str) {
        use std::io::Write as _;
        let stdin = self.0.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{statements}\nSELECT 'done';").expect("write");
        stdin.flush().expect("flush");
        let mut line = String::new();
        let mut out = std::io::BufReader::new(self.0.stdout.as_mut().expect("stdout"));
        while std::io::BufRead::read_line(&mut out, &mut line).is_ok_and(|n| n > 0) {
            if line.trim() == "done" {
                return;
            }
            line.clear();
        }
        panic!("the writer stopped");
    }
}

#[cfg(unix)]
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn ios_reads_and_writes_a_live_wal_database_with_the_hosts_sqlite3() {
    if !sqlite3() {
        return;
    }
    let dir = Dir::new("ios-live");
    ios_tree(&dir.0);
    let support = dir.0.join("Containers/Data/Application/AAAA/Library/Application Support");
    let db = support.join("Live.sqlite");
    sql(
        &db,
        "PRAGMA journal_mode=WAL; CREATE TABLE note(id INTEGER PRIMARY KEY, body TEXT NOT NULL DEFAULT '', data BLOB); \
              CREATE VIEW short AS SELECT id FROM note; INSERT INTO note(body) VALUES ('first');",
    );
    // The app's connection: its rows since are only in the WAL while it is open.
    let mut app = Writer::open(&db, "INSERT INTO note(body) VALUES ('it''s\nsecond'); INSERT INTO note(body) VALUES ('third');");
    assert!(std::fs::metadata(std::path::PathBuf::from(format!("{}-wal", db.display()))).is_ok_and(|m| m.len() > 0), "rows in the WAL");

    let mut host = IosHost::new(dir.0.to_path_buf());
    let path = "Containers/Data/Application/AAAA/Library/Application Support/Live.sqlite";
    let listed = host.list("com.example.app").expect("list");
    assert!(listed.iter().any(|d| d.path == path && d.wal_bytes.is_some_and(|w| w > 0)), "{listed:?}");

    let tables = answer(&mut host, "db_tables", &json!({"bundle_id": "com.example.app", "path": path})).expect("tables");
    assert_eq!(tables[0]["name"], "note");
    assert_eq!(tables[0]["columns"][1], json!({"name": "body", "type": "TEXT", "not_null": true, "default": "''", "pk": 0}));
    assert_eq!((&tables[1]["name"], &tables[1]["type"]), (&json!("short"), &json!("view")));

    for snapshot in [false, true] {
        let q = json!({"bundle_id": "com.example.app", "path": path, "snapshot": snapshot,
            "sql": "SELECT id, body FROM note WHERE id >= :from ORDER BY id", "params": {"from": 2}});
        assert_eq!(
            answer(&mut host, "db_query", &q).map(untokened),
            Ok(json!({"columns": ["id", "body"], "rows": [[2, "it's\nsecond"], [3, "third"]], "row_count": 2, "truncated": false})),
            "snapshot {snapshot}"
        );
    }
    // The limit stops sqlite3 once it is passed.
    let many = json!({"bundle_id": "com.example.app", "path": path, "limit": 2,
        "sql": "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT i FROM n"});
    assert_eq!(
        answer(&mut host, "db_query", &many).map(untokened),
        Ok(json!({"columns": ["i"], "rows": [[1], [2]], "row_count": 2, "truncated": true}))
    );
    // The live view: an unchanged database answers `unchanged` from its stamp; an app's commit
    // (a WAL append) moves the token and the next read sees the row.
    let count = json!({"bundle_id": "com.example.app", "path": path, "sql": "SELECT count(*) FROM note"});
    let first = answer(&mut host, "db_query", &count).expect("count");
    let token = first["token"].as_str().expect("a token").to_owned();
    let poll = with_key(&count, "if_changed", json!(token));
    assert_eq!(answer(&mut host, "db_query", &poll), Ok(json!({"unchanged": true, "token": token})));
    // A coarse mtime clock can't hide it: the append grows the WAL.
    let wal = std::path::PathBuf::from(format!("{}-wal", db.display()));
    let before = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    app.send("INSERT INTO note(body) VALUES ('from the app');");
    assert!(std::fs::metadata(&wal).is_ok_and(|m| m.len() > before), "the commit is in the WAL");
    let moved = answer(&mut host, "db_query", &poll).expect("moved");
    assert_eq!(moved["rows"], json!([[4]]), "{moved}");
    assert!(moved["token"].as_str().is_some_and(|t| t != token), "{moved}");
    let after = with_key(&count, "if_changed", moved["token"].clone());
    assert_eq!(answer(&mut host, "db_query", &after).expect("again")["unchanged"], true);
    // Gone again, so the write below gets id 4.
    app.send("DELETE FROM note WHERE body = 'from the app';");

    // Read-only, and nothing outside the database.
    let write = json!({"bundle_id": "com.example.app", "path": path, "sql": "DELETE FROM note"});
    assert!(answer(&mut host, "db_query", &write).expect_err("an error").contains("readonly"), "query is read-only");
    let attach = json!({"bundle_id": "com.example.app", "path": path, "sql": "ATTACH '/tmp/x.db' AS x"});
    assert!(answer(&mut host, "db_exec", &attach).expect_err("an error").contains("safe mode"));

    let insert = json!({"bundle_id": "com.example.app", "path": path, "sql": "INSERT INTO note(body, data) VALUES (?1, ?2) RETURNING id",
        "params": {"1": "fourth", "2": {"base64": "AP8="}}});
    let out = answer(&mut host, "db_exec", &insert).expect("exec");
    assert_eq!((&out["changes"], &out["rows"], &out["app"]), (&json!(1), &json!([[4]]), &json!("untouched")));
    let check = json!({"bundle_id": "com.example.app", "path": path, "sql": "SELECT body, hex(data) FROM note WHERE id = 4"});
    assert_eq!(answer(&mut host, "db_query", &check).expect("check")["rows"], json!([["fourth", "00FF"]]));
}

/// A store as Core Data writes one (#2518), its model cache from a real one, read by the model's names.
#[cfg(unix)]
#[test]
fn a_core_data_store_reads_by_its_entities_names() {
    if !sqlite3() {
        return;
    }
    let dir = Dir::new("core-data");
    ios_tree(&dir.0);
    let db = dir.0.join("Containers/Data/Application/AAAA/Library/Application Support/Library.sqlite");
    let model: String = sim_core::core_data::LIBRARY_MODEL.iter().map(|b| format!("{b:02x}")).collect();
    sql(
        &db,
        &format!(
            "CREATE TABLE ZAUTHOR (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZFULLNAME VARCHAR); \
             CREATE TABLE ZBOOKENTRY (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISREAD INTEGER, ZWRITTENBY INTEGER, \
             ZPUBLISHEDAT TIMESTAMP, ZTITLE VARCHAR); \
             CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR, Z_SUPER INTEGER, Z_MAX INTEGER); \
             CREATE TABLE Z_MODELCACHE (Z_CONTENT BLOB); \
             INSERT INTO Z_PRIMARYKEY VALUES (1, 'Author', 0, 1), (2, 'BookEntry', 0, 2); INSERT INTO Z_MODELCACHE VALUES (X'{model}'); \
             INSERT INTO ZAUTHOR VALUES (1, 1, 1, 'Ada'); \
             INSERT INTO ZBOOKENTRY VALUES (1, 2, 1, 0, 1, 0.5, 'Notes'), (2, 2, 1, 1, NULL, NULL, 'Other');"
        ),
    );
    let mut host = IosHost::new(dir.0.to_path_buf());
    let ask = |extra: Value| {
        let mut p =
            json!({"bundle_id": "com.example.app", "path": "Containers/Data/Application/AAAA/Library/Application Support/Library.sqlite"});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        p
    };
    let tables = answer(&mut host, "db_tables", &ask(json!({}))).expect("tables");
    let book = tables.as_array().expect("tables").iter().find(|t| t["name"] == "ZBOOKENTRY").expect("the table");
    assert_eq!(book["entities"], json!(["BookEntry"]));
    let column = |name: &str| book["columns"].as_array().expect("columns").iter().find(|c| c["name"] == name).expect("column").clone();
    assert_eq!((&column("ZPUBLISHEDAT")["attribute"], &column("ZPUBLISHEDAT")["attribute_type"]), (&json!("publishedAt"), &json!("date")));
    assert_eq!((&column("ZWRITTENBY")["attribute"], &column("ZWRITTENBY")["relationship"]), (&json!("writtenBy"), &json!("Author")));
    assert_eq!(column("Z_OPT").get("attribute"), None);

    for snapshot in [false, true] {
        let q = ask(json!({"core_data": true, "snapshot": snapshot, "params": {"read": 0},
            "sql": "SELECT b.title, b.publishedAt, a.fullName FROM BookEntry b LEFT JOIN Author a ON a.Z_PK = b.writtenBy WHERE b.isRead = :read"}));
        let out = answer(&mut host, "db_query", &q).expect("query");
        assert_eq!(out["columns"], json!(["title", "publishedAt", "fullName"]), "snapshot {snapshot}");
        assert_eq!(out["rows"], json!([["Notes", "2001-01-01T00:00:00.500Z", "Ada"]]), "snapshot {snapshot}");
    }
    let raw = answer(&mut host, "db_query", &ask(json!({"core_data": true, "sql": "SELECT count(*) FROM ZBOOKENTRY"}))).expect("raw");
    assert_eq!(raw["rows"], json!([[2]]));
    let write = ask(json!({"core_data": true, "sql": "DELETE FROM ZAUTHOR"}));
    assert!(answer(&mut host, "db_query", &write).expect_err("read-only").contains("readonly"));

    let plain = dir.0.join("Containers/Data/Application/AAAA/Library/Application Support/Plain.sqlite");
    sql(&plain, "CREATE TABLE note(id INTEGER);");
    let q = json!({"bundle_id": "com.example.app", "core_data": true, "sql": "SELECT 1",
        "path": "Containers/Data/Application/AAAA/Library/Application Support/Plain.sqlite"});
    assert!(answer(&mut host, "db_query", &q).expect_err("not a store").contains("isn't a Core Data store"));
    let q = json!({"bundle_id": "a.b", "path": "x", "sql": "SELECT 1", "core_data": true});
    assert!(request(Platform::Android, "db_query", &q).err().is_some_and(|e| e.contains("iOS's")));
}

#[cfg(unix)]
#[test]
fn the_android_scripts_run_under_a_posix_shell() {
    if !sqlite3() {
        return;
    }
    // The guest's data directory, as run-as starts in it.
    let dir = Dir::new("android-sh");
    let data = dir.0.join("data/user/0/com.a");
    std::fs::create_dir_all(data.join("databases")).expect("databases");
    std::fs::write(data.join("databases/fake.db"), b"not a database").expect("fake");
    let db = data.join("databases/notes.db");
    sql(&db, "PRAGMA journal_mode=WAL; CREATE TABLE t(a); INSERT INTO t VALUES (1);");
    let _app = Writer::open(&db, "INSERT INTO t VALUES (2);");

    let listed = run_host(&data, ANDROID_LIST, std::time::Duration::from_secs(30), 1 << 20).expect("list");
    let files = parse_android_list(&listed.stdout, "data/user/0/com.a");
    assert_eq!(files.len(), 1, "{listed:?}");
    assert_eq!(files[0].path, "data/user/0/com.a/databases/notes.db");
    assert!(files[0].wal_bytes.is_some_and(|w| w > 0), "{files:?}");

    let at = android_locate("com.a", &files[0].path).expect("locate");
    for snapshot in [None, Some("cache/.simee-db-t".to_owned())] {
        let plan = Plan {
            sql: vec!["SELECT a FROM t ORDER BY a".into()],
            params: Vec::new(),
            write: false,
            head: Some(1 << 20),
            snapshot: snapshot.clone(),
        };
        let ran = run_host(&data, &script(&plan, &at.rel), std::time::Duration::from_secs(30), 1 << 20).expect("run");
        assert_eq!(outcome(&ran, plan.head), Ok(()), "{ran:?}");
        assert_eq!(parse_sets(&ran.stdout).expect("sets")[0].rows, vec![vec![json!(1)], vec![json!(2)]], "snapshot {snapshot:?}");
        let stamp = sim_core::db_stamp::DbStamp::parse(&ran.stderr).expect("this host's stat and cksum give readings");
        assert!(stamp.wal_header.is_some(), "{stamp:?}");
        // The app's connection is open, so the WAL index is there: a broken -shm read would drop
        // the token back to one a same-tick commit doesn't move.
        assert!(std::fs::metadata(format!("{}-shm", db.display())).is_ok(), "the -shm exists");
        assert!(stamp.shm_header.is_some(), "{stamp:?}");
        // The stamp alone reads the same files the same way.
        let only = run_host(&data, &stamp_script(&at.rel), std::time::Duration::from_secs(30), 1 << 20).expect("stamp");
        assert_eq!((only.code, sim_core::db_stamp::DbStamp::parse(&only.stderr)), (Some(0), Some(stamp)), "{only:?}");
    }
    assert!(!data.join("cache/.simee-db-t").exists(), "the snapshot's copy is removed");

    // A rollback-journal database: no WAL, so no headers; the token holds until a write.
    let journal = data.join("databases/journal.db");
    sql(&journal, "PRAGMA journal_mode=DELETE; CREATE TABLE j(a); INSERT INTO j VALUES (1);");
    let journal_at = android_locate("com.a", "data/user/0/com.a/databases/journal.db").expect("locate");
    let read = || {
        let ran = run_host(&data, &stamp_script(&journal_at.rel), std::time::Duration::from_secs(30), 1 << 20).expect("stamp");
        assert_eq!(ran.code, Some(0), "{ran:?}");
        sim_core::db_stamp::DbStamp::parse(&ran.stderr).expect("a rollback-journal database has readings")
    };
    let first = read();
    assert_eq!((&first.wal, &first.wal_header, &first.shm_header), (&sim_core::db_stamp::FileStamp::Missing, &None, &None), "{first:?}");
    assert_eq!(read().token(), first.token(), "no write, the same token");
    // Pages enough to grow the file, so a coarse mtime clock can't hide the write.
    sql(&journal, "INSERT INTO j SELECT randomblob(65536);");
    let written = read();
    assert_ne!(written.token(), first.token(), "{first:?} {written:?}");
    assert_eq!(read().token(), written.token(), "settled again");
    let missing = Plan { sql: vec!["SELECT 1".into()], params: Vec::new(), write: false, head: None, snapshot: None };
    let ran = run_host(&data, &script(&missing, "databases/none.db"), std::time::Duration::from_secs(30), 1 << 20).expect("run");
    assert_eq!(outcome(&ran, None), Err("no such database: databases/none.db".into()));
    std::os::unix::fs::symlink(dir.0.join("outside.db"), data.join("databases/out.db")).expect("symlink");
    sql(&dir.0.join("outside.db"), "CREATE TABLE x(a);");
    let ran = run_host(&data, &script(&missing, "databases/out.db"), std::time::Duration::from_secs(30), 1 << 20).expect("run");
    assert_eq!(outcome(&ran, None), Err("path escapes the container".into()));
}

#[test]
fn help_lists_both_platforms_for_the_database_methods() {
    let help = crate::methods::call(&mut crate::methods::Session::default(), "help", &json!({"full": true})).expect("help");
    for method in METHODS {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
    }
}

#[test]
fn root_reads_a_copy_and_only_reads() {
    assert!(!root_param("db_query", &json!({})).expect("takes root"));
    assert!(root_param("db_query", &json!({"root": true})).expect("takes root"));
    assert!(root_param("db_tables", &json!({"root": true})).expect("takes root"));
    for m in ["db_exec", "db_list"] {
        let e = root_param(m, &json!({"root": true})).expect_err("refused");
        assert!(e.contains(m) && e.contains("copy"), "{e}");
    }
    assert!(root_param("db_query", &json!({"root": "yes"})).is_err());
}

/// #4202 with the host's own `sqlite3`: a blob of `00 ff 10` comes back as `{base64}`, not as a
/// string that differs by platform, a text that looks like it stays text, and a parameter takes
/// the answer back.
#[cfg(unix)]
#[test]
fn a_blob_column_comes_back_as_base64_from_the_real_sqlite3() {
    if !sqlite3() {
        return;
    }
    let dir = Dir::new("blob");
    ios_tree(&dir.0);
    let db = dir.0.join("Containers/Data/Application/AAAA/Library/Application Support/Blob.sqlite");
    sql(
        &db,
        "CREATE TABLE b(id INTEGER PRIMARY KEY, data BLOB, note TEXT); \
         INSERT INTO b(data, note) VALUES (x'00ff10', '00ff10'), (x'', 'two' || char(10) || 'lines'), (NULL, 'it''s');",
    );
    let mut host = IosHost::new(dir.0.to_path_buf());
    let path = "Containers/Data/Application/AAAA/Library/Application Support/Blob.sqlite";
    let ask = |host: &mut IosHost, extra: Value| {
        let mut p = json!({"bundle_id": "com.example.app", "path": path, "sql": "SELECT id, data, note FROM b ORDER BY id"});
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        answer(host, "db_query", &p).expect("query")
    };
    let got = ask(&mut host, json!({}));
    assert_eq!(got["columns"], json!(["id", "data", "note"]));
    assert_eq!(got["rows"], json!([[1, {"base64": "AP8Q"}, "00ff10"], [2, {"base64": ""}, "two\nlines"], [3, null, "it's"]]), "{got}");
    // The answer is what a parameter takes: the same row found by its blob.
    let found = ask(&mut host, json!({"sql": "SELECT id FROM b WHERE data = ?1", "params": {"1": got["rows"][0][1].clone()}}));
    assert_eq!(found["rows"], json!([[1]]), "{found}");
}

/// `-quote` prints a text's newlines as they are, so a row can span lines: rows are counted by the
/// parser, never by `head`'s lines.
#[test]
fn multi_line_texts_are_whole_rows_and_a_cut_stream_says_truncated() {
    let out = "'a'\n'a\nb'\n'c\nd'\n'e'\n'simee_set_end'\n1\n";
    let sets = parse_sets(out).expect("sets");
    assert_eq!(sets[0].rows, vec![vec![json!("a\nb")], vec![json!("c\nd")], vec![json!("e")]]);
    assert_eq!(query_result(sets, 2)["truncated"], json!(true));
    assert_eq!(query_result(sets_of(out), 3)["truncated"], json!(false));

    // Through the method: the stream reached the byte bound, so rows may be missing.
    let p = json!({"bundle_id": "com.a", "path": "data/user/0/com.a/databases/n.db", "sql": "SELECT a FROM t", "limit": 10});
    let full = "'a'\n".to_owned() + &"'x'\n".repeat(READ_BYTES / 4);
    let mut f = Fake::new(Platform::Android, vec![ran(&full[..READ_BYTES], "simee-exit:141\n", 0)]);
    assert_eq!(answer(&mut f, "db_query", &p).expect("answer")["truncated"], json!(true));
    let mut f = Fake::new(Platform::Android, vec![ran("'a'\n'x'\n", "simee-exit:0\n", 0)]);
    assert_eq!(answer(&mut f, "db_query", &p).expect("answer")["truncated"], json!(false));
    assert!(f.scripts[0].contains(&format!("| head -c {READ_BYTES}\n")), "{}", f.scripts[0]);
}

fn sets_of(out: &str) -> Vec<Set> {
    parse_sets(out).expect("sets")
}

/// A one-column row holding the marker's name is data unless the marker's own row follows.
#[test]
fn a_row_named_like_the_set_end_marker_is_data() {
    let sets = sets_of("'a'\n'simee_set_end'\n'x'\n'simee_set_end'\n1\n'b'\n2\n'simee_set_end'\n1\n");
    assert_eq!(sets.len(), 2, "{sets:?}");
    assert_eq!(sets[0].rows, vec![vec![json!("simee_set_end")], vec![json!("x")]]);
    assert_eq!(sets[1].rows, vec![vec![json!(2)]]);
}

/// SQLite 3.50+ prints a text with a control character other than tab and newline as `unistr`.
#[test]
fn a_unistr_text_is_decoded() {
    let sets = sets_of("'a','b'\nunistr('a\\u0001b'),unistr('it''s\\\\ \\U0001F600 \\000d\n\\+00000A')\n3,unistr('x')\n");
    assert_eq!(sets[0].rows[0], vec![json!("a\u{1}b"), json!("it's\\ \u{1F600} \r\n\n")]);
    assert_eq!(sets[0].rows[1], vec![json!(3), json!("x")]);
    assert!(parse_sets("'a'\nunistr('\\uZZ')\n").expect_err("bad").contains("isn't a character"));
    // A row cut inside `unistr(` ends the reading with the whole rows before it.
    assert_eq!(sets_of("'a'\n1\nunistr('a\\u00")[0].rows, vec![vec![json!(1)]]);
    assert_eq!(sets_of("'a'\n1\nunistr('a')")[0].rows, vec![vec![json!(1)]]);
}

/// What the host's `sqlite3` prints for control characters, whichever form it uses.
#[cfg(unix)]
#[test]
fn control_characters_in_real_sqlite_output_are_read() {
    if !sqlite3() {
        return;
    }
    let out = Command::new("sqlite3")
        .args([
            "-safe",
            "-quote",
            "-header",
            ":memory:",
            "SELECT 'a' || char(1) || 'b' AS t, 'c' || char(13) || 'd' || char(10) || 'e' AS u",
        ])
        .output()
        .expect("sqlite3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sets = sets_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(sets[0].rows, vec![vec![json!("a\u{1}b"), json!("c\rd\ne")]]);
}

#[test]
fn a_probe_reads_what_the_script_printed() {
    let ok = |out: &str| Ran { stdout: out.into(), code: Some(0), ..Ran::default() };
    assert_eq!(parse_probe(&ok("simee-probe:rows\n")), Probe { readable: Some(true), empty: Some(false) });
    assert_eq!(parse_probe(&ok("simee-probe:empty\n")), Probe { readable: Some(true), empty: Some(true) });
    assert_eq!(parse_probe(&ok("simee-probe:unreadable\n")), Probe { readable: Some(false), empty: None });
    // No sqlite3 (exit 127), no marker or a run that failed: not known.
    assert_eq!(parse_probe(&Ran { code: Some(127), ..Ran::default() }), Probe::default());
    assert_eq!(parse_probe(&ok("")), Probe::default());
    let script = probe_script("databases/n.db");
    assert!(script.contains("-readonly") && script.contains("LIMIT 1") && !script.contains("PRAGMA"), "{script}");
}

#[test]
fn db_list_says_which_databases_are_readable_and_empty() {
    let mut f = Fake::new(Platform::Android, vec![ran("simee-probe:rows\n", "", 0)]);
    let out = answer(&mut f, "db_list", &json!({"bundle_id": "com.a"})).expect("list");
    assert_eq!((&out[0]["readable"], &out[0]["empty"]), (&json!(true), &json!(false)));
    assert!(f.scripts[0].contains("sqlite_master"), "{}", f.scripts[0]);
}

#[cfg(unix)]
#[test]
fn db_list_probes_real_databases_with_the_hosts_sqlite3() {
    if !sqlite3() {
        return;
    }
    let dir = Dir::new("ios-probe");
    ios_tree(&dir.0);
    let support = dir.0.join("Containers/Data/Application/AAAA/Library/Application Support");
    sql(
        &support.join("Full.sqlite"),
        "CREATE TABLE a(x); CREATE TABLE \"we\"\"ird\"(x); INSERT INTO \"we\"\"ird\" VALUES (1); CREATE VIEW v AS SELECT x FROM a;",
    );
    sql(&support.join("Blank.sqlite"), "CREATE TABLE a(x); CREATE VIEW v AS SELECT 1 AS x;");
    let mut host = IosHost::new(dir.0.to_path_buf());
    let out = answer(&mut host, "db_list", &json!({"bundle_id": "com.example.app"})).expect("list");
    let state = |name: &str| {
        let row = out.as_array().expect("array").iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {out}"));
        (row["readable"].clone(), row["empty"].clone())
    };
    assert_eq!(state("Full.sqlite"), (json!(true), json!(false)));
    assert_eq!(state("Blank.sqlite"), (json!(true), json!(true)));
    // The tree's Model.sqlite is SQLite's magic and zeros: listed, but not a database sqlite3 can read.
    assert_eq!(state("Model.sqlite"), (json!(false), Value::Null));
}
