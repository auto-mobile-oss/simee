use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use sim_api::Session;

use super::*;
use crate::Action;
use crate::registry::testing::{info, press, settle, window};
use crate::sidebar::PaneId;

const APP: &str = "com.example.shop";
const SHOP: &str = "data/user/0/com.example.shop/databases/shop.db";

fn orders() -> Value {
    json!([
        {"name": "orders", "type": "table", "sql": "CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT, qty INTEGER)", "columns": [
            {"name": "id", "type": "INTEGER", "not_null": false, "default": null, "pk": 1},
            {"name": "item", "type": "TEXT", "not_null": true, "default": null, "pk": 0},
            {"name": "qty", "type": "INTEGER", "not_null": true, "default": "1", "pk": 0},
        ]},
        {"name": "log", "type": "table", "sql": "CREATE TABLE log (line TEXT)", "columns": [
            {"name": "line", "type": "TEXT", "not_null": false, "default": null, "pk": 0},
        ]},
        {"name": "totals", "type": "view", "sql": "CREATE VIEW totals AS …", "columns": [{"name": "n", "type": "", "pk": 0}]},
    ])
}

/// A model with the app picked, `SHOP` listed and its tables read, as the API would leave it.
fn picked() -> Db {
    let mut db = Db { apps: vec![APP.into()], ..Db::default() };
    db.perform(Op::App(APP.into()));
    let asks = db.take_asks();
    assert_eq!(asks.iter().map(|a| a.method).collect::<Vec<_>>(), ["db_list"]);
    assert_eq!(asks[0].params["bundle_id"], json!(APP));
    db.sent(Kind::List, 1);
    assert!(db.answered(Kind::List, 1, Some(APP), &json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192}])));
    // The one database is the one shown: its tables are asked for.
    assert_eq!(db.path.as_deref(), Some(SHOP));
    let asks = db.take_asks();
    assert_eq!((asks[0].method, &asks[0].params["path"]), ("db_tables", &json!(SHOP)));
    db.sent(Kind::Tables, 2);
    assert!(db.answered(Kind::Tables, 2, Some(APP), &orders()));
    db
}

// ----- model ------------------------------------------------------------------------------------

#[test]
fn listing_and_tables() {
    let found = files(&json!([
        {"path": SHOP, "name": "shop.db", "container": "data", "bytes": 98304, "wal_bytes": 4120},
        {"path": "Containers/Shared/AppGroup/9F/g.sqlite", "container": "group.com.example", "bytes": 4096},
        {"name": "no path"},
    ]));
    assert_eq!(found.len(), 2, "an entry with no path is skipped");
    assert_eq!((found[0].wal_bytes, found[1].name.as_str(), found[1].container.as_str()), (Some(4120), "g.sqlite", "group.com.example"));

    let db = picked();
    assert_eq!(db.tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["orders", "log", "totals"]);
    assert_eq!(db.tables[0].key(), ["id"]);
    assert!(db.tables[1].key().is_empty() && db.tables[2].is_view());

    // Two databases: none is picked for the person.
    let mut two = Db::default();
    two.perform(Op::App(APP.into()));
    two.take_asks();
    two.sent(Kind::List, 1);
    two.answered(Kind::List, 1, Some(APP), &json!([{"path": "a.db"}, {"path": "b.db"}]));
    assert!(two.path.is_none() && two.take_asks().is_empty());

    // An answer for another app, or one a newer call replaced, is dropped.
    let mut db = picked();
    db.sent(Kind::Tables, 7);
    assert!(!db.answered(Kind::Tables, 7, Some("com.other"), &json!([])));
    assert!(!db.answered(Kind::Tables, 6, Some(APP), &json!([])));
    assert_eq!(db.tables.len(), 3, "kept");
}

#[test]
fn a_table_pages_and_a_rowid_table_reads_its_rowid() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    let asks = db.take_asks();
    let [ask] = asks.as_slice() else { panic!("{asks:?}") };
    assert_eq!(ask.method, "db_query");
    assert_eq!(ask.params["sql"], json!(format!("SELECT * FROM \"orders\" LIMIT {} OFFSET 0", PAGE + 1)));
    assert_eq!(ask.params["limit"], json!(PAGE));
    assert!(ask.params.get("if_changed").is_none(), "a fresh read");
    db.sent(Kind::Rows, 3);
    let page: Vec<Value> = (1..=PAGE).map(|i| json!([i, format!("item {i}"), 1])).collect();
    assert!(db.answered(
        Kind::Rows,
        3,
        Some(APP),
        &json!({"columns": ["id", "item", "qty"], "rows": page, "truncated": true, "token": "t1"})
    ));
    assert_eq!(db.token.as_deref(), Some("t1"));

    db.perform(Op::Page(2));
    let asks = db.take_asks();
    assert_eq!(asks[0].params["sql"], json!(format!("SELECT * FROM \"orders\" LIMIT {} OFFSET {}", PAGE + 1, 2 * PAGE)));

    db.perform(Op::Table("log".into()));
    let asks = db.take_asks();
    assert_eq!(asks[0].params["sql"], json!(format!("SELECT _rowid_ AS \"_rowid_\", * FROM \"log\" LIMIT {} OFFSET 0", PAGE + 1)));
    assert_eq!(ident("we\"ird"), "\"we\"\"ird\"");
}

#[test]
fn a_failed_query_shows_under_the_box_and_a_good_one_clears_it() {
    let mut db = picked();
    db.perform(Op::Run);
    assert_eq!(db.query_error.as_deref(), Some("type a query to run"));
    assert!(db.take_asks().is_empty());
    db.query = TextEdit::new("SELECT FORM nope");
    db.perform(Op::Run);
    let asks = db.take_asks();
    assert_eq!((asks[0].params["sql"].as_str(), asks[0].params["limit"].as_u64()), (Some("SELECT FORM nope"), Some(QUERY_LIMIT as u64)));
    db.sent(Kind::Rows, 4);
    assert!(db.failed(Kind::Rows, 4, Some(APP), "near \"FORM\": syntax error".into()));
    assert_eq!(db.query_error.as_deref(), Some("near \"FORM\": syntax error"));
    assert!(db.error.is_none(), "inline, not the pane's error");
    db.query = TextEdit::new("SELECT 1 AS one");
    db.perform(Op::Run);
    db.take_asks();
    db.sent(Kind::Rows, 5);
    assert!(db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["one"], "rows": [[1]], "token": "t"})));
    assert!(db.query_error.is_none());
}

/// A live check comes due once a second, one at a time, with the last token; an `unchanged`
/// answer, or the same rows again, changes nothing shown.
#[test]
fn live_checks_are_paced_and_unchanged_changes_nothing() {
    let mut db = picked();
    assert_eq!(db.due(0.0), None, "nothing shown, nothing checked");
    db.perform(Op::Table("orders".into()));
    db.take_asks();
    db.sent(Kind::Rows, 3);
    assert_eq!(db.due(0.0), Some(INTERVAL), "the read is out");
    let rows = json!({"columns": ["id"], "rows": [[1]], "token": "t1"});
    assert!(db.answered(Kind::Rows, 3, Some(APP), &rows));
    assert_eq!(db.due(10.0), Some(INTERVAL), "an interval from the answer");
    assert!(db.due(10.4).is_some_and(|s| (s - (INTERVAL - 0.4)).abs() < 1e-9));
    assert!(db.take_asks().is_empty());
    assert_eq!(db.due(11.0), Some(INTERVAL));
    let asks = db.take_asks();
    assert_eq!(asks[0].params["if_changed"], json!("t1"));
    db.sent(Kind::Rows, 4);
    assert_eq!(db.due(13.0), Some(INTERVAL), "one at a time");
    assert!(db.take_asks().is_empty());
    assert!(!db.answered(Kind::Rows, 4, Some(APP), &json!({"unchanged": true, "token": "t1"})), "no redraw");
    // A token that moved for another table's commit: the same rows, no redraw either.
    db.due(14.0);
    db.take_asks();
    db.sent(Kind::Rows, 5);
    assert!(!db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["id"], "rows": [[1]], "token": "t2"})));
    assert_eq!(db.token.as_deref(), Some("t2"), "the next check sends the new token");
    db.due(15.0);
    db.take_asks();
    db.sent(Kind::Rows, 6);
    assert!(db.answered(Kind::Rows, 6, Some(APP), &json!({"columns": ["id"], "rows": [[1], [2]], "token": "t3"})));
}

#[test]
fn a_cell_edit_is_one_bound_update() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    db.take_asks();
    db.sent(Kind::Rows, 3);
    db.answered(Kind::Rows, 3, Some(APP), &json!({"columns": ["id", "item", "qty"], "rows": [[7, "tote", 2]], "token": "t"}));
    db.begin_edit(0, 2);
    assert_eq!(db.edit.text, "2");
    db.edit = TextEdit::new(" 5 ");
    let tool = db.edit_tool().expect("a write");
    assert!(tool.asks_first() && tool.consequence == WRITES);
    let crate::tools::Does::Act(Action::Debug(DebugAction::Db(Op::Exec { path, sql, params }))) = &tool.does else {
        panic!("{:?}", tool.does)
    };
    assert_eq!((path.as_str(), sql.as_str()), (SHOP, "UPDATE \"orders\" SET \"qty\" = ?1 WHERE \"id\" = ?2"));
    assert_eq!(params, &json!({"1": 5, "2": 7}));
    assert!(tool.question().contains("Set qty to 5 in orders where id 7"));

    // Text stays text; NULL is null.
    assert_eq!(cell_value("TEXT", "42"), json!("42"));
    assert_eq!(cell_value("REAL", "1.5"), json!(1.5));
    assert_eq!(cell_value("INTEGER", "null"), Value::Null);

    // A table with no key is edited by its rowid, which itself isn't edited.
    db.perform(Op::Table("log".into()));
    db.take_asks();
    db.sent(Kind::Rows, 4);
    db.answered(Kind::Rows, 4, Some(APP), &json!({"columns": ["_rowid_", "line"], "rows": [[12, "hi"]], "token": "t"}));
    db.begin_edit(0, 1);
    db.edit = TextEdit::new("bye");
    let tool = db.edit_tool().expect("a write");
    let crate::tools::Does::Act(Action::Debug(DebugAction::Db(Op::Exec { sql, params, .. }))) = &tool.does else { panic!() };
    assert_eq!(sql, "UPDATE \"log\" SET \"line\" = ?1 WHERE _rowid_ = ?2");
    assert_eq!(params, &json!({"1": "bye", "2": 12}));
    db.begin_edit(0, 0);
    assert!(db.edit_tool().is_err());

    // A view's cells aren't edited.
    db.perform(Op::Table("totals".into()));
    assert!(!db.editable());
}

#[test]
fn a_write_goes_ahead_of_the_reads_that_show_it() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    db.take_asks();
    db.perform(Op::Exec { path: SHOP.into(), sql: "DELETE FROM orders".into(), params: json!({}) });
    let asks = db.take_asks();
    assert_eq!(asks.iter().map(|a| a.method).collect::<Vec<_>>(), ["db_exec", "db_tables", "db_query"]);
    db.sent(Kind::Exec, 9);
    assert!(db.answered(Kind::Exec, 9, Some(APP), &json!({"changes": 3, "app": "untouched", "running": true})));
    assert!(db.change.as_deref().is_some_and(|c| c.starts_with("Wrote: 3 rows changed")));
    // A write for a database no longer shown writes nothing.
    db.perform(Op::Exec { path: "other.db".into(), sql: "DELETE FROM x".into(), params: json!({}) });
    assert!(db.take_asks().is_empty() && db.error.is_some());
}

// ----- view -------------------------------------------------------------------------------------

fn ios(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Database, false, true);
}

fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
    info(rt, key).and_then(|e| e.text).unwrap_or_default()
}

#[test]
fn the_pane_lists_databases_tables_and_a_page_of_rows() {
    let mut rt = window(ios);
    rt.poll = None;
    for key in ["panel-database", "db-apps", "db-files", "db-file-0", "db-file-1", "db-tables", "db-table-orders", "db-query", "db-head"] {
        assert!(info(&rt, key).is_some(), "{key}");
    }
    assert!(texts(&rt, "db-view-title").starts_with("orders: rows 1–5"));
    assert_eq!(texts(&rt, "db-cell-1-1"), "Wool socks");
    assert_eq!(texts(&rt, "db-cell-3-3"), "NULL");
    assert!(info(&rt, "db-next").is_none() && info(&rt, "db-prev").is_none(), "one page");
    press(&mut rt, "db-table-customers");
    assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Db(Op::Table("customers".into())))]);
    rt.state.actions.clear();
    press(&mut rt, "db-run");
    assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Db(Op::Run))]);
    rt.state.actions.clear();
    // More rows than a page: the next one.
    if let Some(r) = &mut rt.state.debug.db.rows {
        r.truncated = true;
    }
    rt.update(|_, _| {});
    settle(&mut rt);
    press(&mut rt, "db-next");
    assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Db(Op::Page(1)))]);
}

#[test]
fn a_query_error_shows_inline() {
    let rt = window(query_error_scene);
    assert!(texts(&rt, "db-query-error").contains("readonly database"));
    let (q, e) = (info(&rt, "db-query").expect("box").rect, info(&rt, "db-query-error").expect("error").rect);
    assert!(e[1] > q[1], "under the box");
    assert!(info(&rt, "db-rows").is_none());
    let rt = window(query_scene);
    assert!(info(&rt, "db-query-error").is_none() && info(&rt, "db-browse").is_some());
    assert_eq!(texts(&rt, "db-view-title"), "Query: 4 rows");
}

#[test]
fn an_edit_asks_through_the_sheet() {
    let mut rt = window(ios);
    rt.poll = None;
    press(&mut rt, "db-cell-1-2");
    assert_eq!(rt.state.debug.db.editing, Some((1, 2)));
    rt.state.debug.db.edit = TextEdit::new("4");
    rt.update(|_, _| {});
    settle(&mut rt);
    assert!(info(&rt, "db-edit").is_some());
    press(&mut rt, "db-edit-save");
    assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, nothing ran");
    assert!(texts(&rt, "tool-confirm-body").contains("UPDATE \"orders\" SET \"qty\" = ?1 WHERE \"id\" = ?2"));
    press(&mut rt, "tool-confirm-cancel");
    assert!(rt.state.actions.is_empty(), "Cancel writes nothing");
    press(&mut rt, "db-edit-save");
    press(&mut rt, "tool-confirm-yes");
    let path = rt.state.debug.db.path.clone().expect("a database");
    assert_eq!(
        rt.state.actions,
        [Action::Debug(DebugAction::Db(Op::Exec {
            path,
            sql: "UPDATE \"orders\" SET \"qty\" = ?1 WHERE \"id\" = ?2".into(),
            params: json!({"1": 4, "2": 2}),
        }))]
    );

    // The query box's Write… asks too.
    let mut rt = window(query_scene);
    rt.poll = None;
    press(&mut rt, "db-write");
    assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty());
    assert!(texts(&rt, "tool-confirm-body").contains("SELECT item"));
}

#[test]
fn every_scene_renders() {
    for (name, scene) in &SCENES {
        let mut rt = window(*scene);
        rt.poll = None;
        settle(&mut rt);
        assert!(info(&rt, "panel-database").is_some(), "{name}");
    }
    assert!(info(&window(edit_scene), "db-edit").is_some());
    assert!(info(&window(confirm_scene), "tool-confirm-sheet").is_some());
}

// ----- with the API -----------------------------------------------------------------------------

static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
static COMMITTED: AtomicBool = AtomicBool::new(false);

fn fake(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
    let committed = COMMITTED.load(Ordering::SeqCst);
    let token = if committed { "t2" } else { "t1" };
    match method {
        "apps" => Ok(json!([APP])),
        "db_list" => Ok(json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192}])),
        "db_tables" => Ok(orders()),
        "db_query" if p["sql"].as_str().is_some_and(|s| s.contains("bogus")) => Err("near \"bogus\": syntax error".into()),
        "db_query" if p["if_changed"] == token => Ok(json!({"unchanged": true, "token": token})),
        "db_query" => {
            let rows = if committed { json!([[1, "tote", 2], [2, "socks", 3]]) } else { json!([[1, "tote", 2]]) };
            Ok(json!({"columns": ["id", "item", "qty"], "rows": rows, "row_count": 1, "truncated": false, "token": token}))
        }
        "db_exec" => Ok(json!({"changes": 1, "columns": [], "rows": [], "app": "untouched", "running": true, "through": "sqlite_locking"})),
        _ => Ok(json!([])),
    }
}

/// Drains until the jobs are done; whether any drain said something shown changed.
fn pump(d: &mut Debug) -> bool {
    let (start, mut idle, mut any) = (Instant::now(), 0, false);
    while idle < 3 {
        assert!(start.elapsed() < Duration::from_secs(10), "the jobs finished");
        let (changed, _) = d.drain();
        any |= changed;
        idle = if d.busy == 0 && !changed { idle + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
    any
}

fn methods() -> Vec<String> {
    CALLS.lock().expect("calls").drain(..).map(|(m, _)| m).collect()
}

/// The pane's calls through the worker: listing, tables, rows, live checks that redraw only on a
/// change, an inline query error and a confirmed write followed by the reads that show it.
#[test]
fn through_the_worker() {
    let mut d = Debug::default();
    d.start_with(Arc::new(|| {}), fake);
    d.aim("A", true);
    d.set_pane(Some(PaneId::Database));
    CALLS.lock().expect("calls").clear();
    d.perform("A", DebugAction::Db(Op::App(APP.into())));
    pump(&mut d);
    assert_eq!(methods(), ["db_list", "db_tables"], "the one database's tables, on its own");
    assert_eq!(d.db.tables.len(), 3);

    d.perform("A", DebugAction::Db(Op::Table("orders".into())));
    assert!(pump(&mut d), "the rows show");
    assert_eq!(methods(), ["db_query"]);
    assert_eq!(d.db.rows.as_ref().map(|r| r.rows.len()), Some(1));

    // Checks: once a second, and an unchanged answer doesn't redraw.
    assert_eq!(d.due("A", 100.0), Some(INTERVAL));
    assert_eq!(d.due("A", 100.5).map(|s| (s * 10.0).round()), Some(5.0));
    assert!(methods().is_empty(), "not due yet");
    d.due("A", 101.0);
    assert!(!pump(&mut d), "unchanged: no redraw");
    let calls: Vec<(String, Value)> = CALLS.lock().expect("calls").drain(..).collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["if_changed"], json!("t1"));
    assert_eq!(calls[0].1["device"], json!("A"));

    // The app commits: the next check reads the new rows and redraws.
    COMMITTED.store(true, Ordering::SeqCst);
    d.due("A", 102.0);
    assert!(pump(&mut d), "changed: redraw");
    assert_eq!(d.db.rows.as_ref().map(|r| r.rows.len()), Some(2));
    assert_eq!(d.db.token.as_deref(), Some("t2"));
    methods();

    // A query error is the box's.
    d.db.query = TextEdit::new("SELECT bogus");
    d.perform("A", DebugAction::Db(Op::Run));
    pump(&mut d);
    assert_eq!(d.db.query_error.as_deref(), Some("near \"bogus\": syntax error"));
    methods();

    // A confirmed write, then what it did.
    d.perform("A", DebugAction::Db(Op::Browse));
    d.perform("A", DebugAction::Db(Op::Table("orders".into())));
    pump(&mut d);
    methods();
    let exec =
        Op::Exec { path: SHOP.into(), sql: "UPDATE \"orders\" SET \"qty\" = ?1 WHERE \"id\" = ?2".into(), params: json!({"1": 4, "2": 1}) };
    d.perform("A", DebugAction::Db(exec));
    pump(&mut d);
    let calls: Vec<(String, Value)> = CALLS.lock().expect("calls").drain(..).collect();
    assert_eq!(calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["db_exec", "db_tables", "db_query"]);
    assert_eq!((&calls[0].1["params"], &calls[0].1["bundle_id"]), (&json!({"1": 4, "2": 1}), &json!(APP)));
    assert!(d.db.change.as_deref().is_some_and(|c| c.starts_with("Wrote: 1 row changed")));
}
