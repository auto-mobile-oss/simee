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

/// Takes the calls waiting and marks the newest of `kind` sent as submission `seq`.
fn send(db: &mut Db, kind: Kind, seq: u64) -> Vec<Ask> {
    let asks = db.take_asks();
    let ask = asks.iter().rev().find(|a| a.kind == kind).unwrap_or_else(|| panic!("no {kind:?} in {asks:?}"));
    db.sent(ask, seq);
    asks
}

/// A model with the app picked, `SHOP` listed and its tables read, as the API would leave it.
fn picked() -> Db {
    let mut db = Db { apps: vec![APP.into()], ..Db::default() };
    db.perform(Op::App(APP.into()));
    let asks = send(&mut db, Kind::List, 1);
    assert_eq!(asks.iter().map(|a| a.method).collect::<Vec<_>>(), ["db_list"]);
    assert_eq!(asks[0].params["bundle_id"], json!(APP));
    assert!(db.answered(Kind::List, 1, Some(APP), &json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192}])));
    // The one database is the one shown: its tables are asked for.
    assert_eq!(db.path.as_deref(), Some(SHOP));
    let asks = send(&mut db, Kind::Tables, 2);
    assert_eq!((asks[0].method, &asks[0].params["path"]), ("db_tables", &json!(SHOP)));
    assert!(db.answered(Kind::Tables, 2, Some(APP), &orders()));
    // The first table opens by itself ([`the_first_table_with_rows_opens_by_itself`]); the tests
    // using this model start from the table list instead.
    db.take_asks();
    db.perform(Op::Browse);
    db
}

/// `picked`, left as the pane leaves it: the first table's rows asked for, none answered.
fn opened() -> Db {
    let mut db = Db { apps: vec![APP.into()], ..Db::default() };
    db.perform(Op::App(APP.into()));
    send(&mut db, Kind::List, 1);
    db.answered(Kind::List, 1, Some(APP), &json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192}]));
    send(&mut db, Kind::Tables, 2);
    db.answered(Kind::Tables, 2, Some(APP), &orders());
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

    // Two databases: the one in use (a WAL: a connection has it open) is shown, else the largest.
    let mut two = Db::default();
    two.perform(Op::App(APP.into()));
    send(&mut two, Kind::List, 1);
    two.answered(Kind::List, 1, Some(APP), &json!([{"path": "a.db", "bytes": 9000}, {"path": "b.db", "bytes": 100, "wal_bytes": 32}]));
    assert_eq!(two.path.as_deref(), Some("b.db"));
    let mut big = Db::default();
    big.perform(Op::App(APP.into()));
    send(&mut big, Kind::List, 1);
    big.answered(Kind::List, 1, Some(APP), &json!([{"path": "a.db", "bytes": 9000}, {"path": "b.db", "bytes": 100}]));
    assert_eq!(big.path.as_deref(), Some("a.db"));

    // An answer for another app, or one a newer call replaced, is dropped.
    let mut db = picked();
    db.reload();
    send(&mut db, Kind::List, 7);
    db.reload();
    send(&mut db, Kind::Tables, 7);
    assert!(!db.answered(Kind::Tables, 7, Some("com.other"), &json!([])));
    assert!(!db.answered(Kind::Tables, 6, Some(APP), &json!([])));
    assert_eq!(db.tables.len(), 3, "kept");
}

#[test]
fn a_table_pages_and_a_rowid_table_reads_its_rowid() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    let asks = send(&mut db, Kind::Rows, 3);
    let [ask] = asks.as_slice() else { panic!("{asks:?}") };
    assert_eq!(ask.method, "db_query");
    assert_eq!(ask.params["sql"], json!(format!("SELECT * FROM \"orders\" ORDER BY \"id\" LIMIT {} OFFSET 0", PAGE + 1)));
    assert_eq!(ask.params["limit"], json!(PAGE));
    assert!(ask.params.get("if_changed").is_none(), "a fresh read");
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
    assert_eq!(asks[0].params["sql"], json!(format!("SELECT * FROM \"orders\" ORDER BY \"id\" LIMIT {} OFFSET {}", PAGE + 1, 2 * PAGE)));

    db.perform(Op::Table("log".into()));
    let asks = db.take_asks();
    assert_eq!(
        asks[0].params["sql"],
        json!(format!("SELECT _rowid_ AS \"_rowid_\", * FROM \"log\" ORDER BY _rowid_ LIMIT {} OFFSET 0", PAGE + 1))
    );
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
    let asks = send(&mut db, Kind::Rows, 4);
    assert_eq!((asks[0].params["sql"].as_str(), asks[0].params["limit"].as_u64()), (Some("SELECT FORM nope"), Some(QUERY_LIMIT as u64)));
    assert!(db.failed(Kind::Rows, 4, Some(APP), "near \"FORM\": syntax error".into()));
    assert_eq!(db.query_error.as_deref(), Some("near \"FORM\": syntax error"));
    assert!(db.error.is_none(), "inline, not the pane's error");
    db.query = TextEdit::new("SELECT 1 AS one");
    db.perform(Op::Run);
    send(&mut db, Kind::Rows, 5);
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
    send(&mut db, Kind::Rows, 3);
    assert_eq!(db.due(0.0), Some(INTERVAL), "the read is out");
    let rows = json!({"columns": ["id"], "rows": [[1]], "token": "t1"});
    assert!(db.answered(Kind::Rows, 3, Some(APP), &rows));
    assert_eq!(db.due(10.0), Some(INTERVAL), "an interval from the answer");
    assert!(db.due(10.4).is_some_and(|s| (s - (INTERVAL - 0.4)).abs() < 1e-9));
    assert!(db.take_asks().is_empty());
    assert_eq!(db.due(11.0), Some(INTERVAL));
    let asks = send(&mut db, Kind::Rows, 4);
    assert_eq!(asks[0].params["if_changed"], json!("t1"));
    assert_eq!(db.due(13.0), Some(INTERVAL), "one at a time");
    assert!(db.take_asks().is_empty());
    assert!(!db.answered(Kind::Rows, 4, Some(APP), &json!({"unchanged": true, "token": "t1"})), "no redraw");
    // A token that moved for another table's commit: the same rows, no redraw either.
    db.due(14.0);
    send(&mut db, Kind::Rows, 5);
    assert!(!db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["id"], "rows": [[1]], "token": "t2"})));
    assert_eq!(db.token.as_deref(), Some("t2"), "the next check sends the new token");
    db.due(15.0);
    send(&mut db, Kind::Rows, 6);
    assert!(db.answered(Kind::Rows, 6, Some(APP), &json!({"columns": ["id"], "rows": [[1], [2]], "token": "t3"})));
}

/// A live check whose token moved (a commit, maybe only to the WAL) asks `db_list` again, so the
/// file chip's sizes follow the rows; an unchanged check or a fresh read doesn't (#1865).
#[test]
fn a_moved_token_relists_the_files() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    send(&mut db, Kind::Rows, 3);
    assert!(db.answered(Kind::Rows, 3, Some(APP), &json!({"columns": ["id"], "rows": [[1]], "token": "t1"})));
    assert!(db.take_asks().is_empty(), "a fresh read relists nothing");
    db.due(0.0);
    db.due(1.0);
    send(&mut db, Kind::Rows, 4);
    assert!(!db.answered(Kind::Rows, 4, Some(APP), &json!({"unchanged": true, "token": "t1"})));
    assert!(db.take_asks().is_empty(), "unchanged: nothing relisted");
    db.due(2.0);
    send(&mut db, Kind::Rows, 5);
    // Another table's commit: the same rows, but the WAL grew.
    assert!(!db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["id"], "rows": [[1]], "token": "t2"})));
    let asks = send(&mut db, Kind::List, 6);
    assert_eq!(asks.iter().map(|a| a.method).collect::<Vec<_>>(), ["db_list"]);
    let grown = json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192, "wal_bytes": 32992}]);
    assert!(db.answered(Kind::List, 6, Some(APP), &grown), "the chip redraws");
    assert_eq!(db.files[0].wal_bytes, Some(32992));
    assert!(db.rows.is_some() && db.path.as_deref() == Some(SHOP), "the rows and database stay");
    // The same listing again: no redraw.
    db.reload();
    send(&mut db, Kind::List, 7);
    assert!(!db.answered(Kind::List, 7, Some(APP), &grown));
}

#[test]
fn a_cell_edit_is_one_bound_update() {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    send(&mut db, Kind::Rows, 3);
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
    send(&mut db, Kind::Rows, 4);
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
    assert_eq!(asks.iter().map(|a| a.method).collect::<Vec<_>>(), ["db_exec", "db_list", "db_tables", "db_query"]);
    db.sent(&asks[0], 9);
    assert!(db.answered(Kind::Exec, 9, Some(APP), &json!({"changes": 3, "app": "untouched", "running": true})));
    assert!(db.change.as_deref().is_some_and(|c| c.starts_with("Wrote: 3 rows changed")));
    // A write for a database no longer shown writes nothing.
    db.perform(Op::Exec { path: "other.db".into(), sql: "DELETE FROM x".into(), params: json!({}) });
    assert!(db.take_asks().is_empty() && db.error.is_some());
}

/// `orders` shown with `rows` read as submission `seq`, token `t1`.
fn showing(rows: Value, seq: u64) -> Db {
    let mut db = picked();
    db.perform(Op::Table("orders".into()));
    send(&mut db, Kind::Rows, seq);
    assert!(db.answered(Kind::Rows, seq, Some(APP), &json!({"columns": ["id", "item", "qty"], "rows": rows, "token": "t1"})));
    db
}

fn exec(tool: &Tool) -> (String, String, Value) {
    let crate::tools::Does::Act(Action::Debug(DebugAction::Db(Op::Exec { path, sql, params }))) = &tool.does else {
        panic!("{:?}", tool.does)
    };
    (path.clone(), sql.clone(), params.clone())
}

/// A live refresh that moves rows moves the edit with its row's key: the app deleting an earlier
/// row can't send the write to the row that slid into its place; a row that is gone drops it.
#[test]
fn a_refresh_during_an_edit_keeps_its_row() {
    let mut db = showing(json!([[1, "tote", 1], [2, "socks", 2], [3, "hat", 3]]), 3);
    db.begin_edit(1, 2);
    assert_eq!(db.edit.text, "2");
    db.edit = TextEdit::new("9");
    // The app deletes id 1: id 2 is now the first row, id 3 the second.
    db.due(10.0);
    db.due(11.0);
    send(&mut db, Kind::Rows, 4);
    assert!(db.answered(
        Kind::Rows,
        4,
        Some(APP),
        &json!({"columns": ["id", "item", "qty"], "rows": [[2, "socks", 2], [3, "hat", 3]], "token": "t2"})
    ));
    assert!(db.editing_at(0, 2), "the edit followed id 2");
    assert_eq!(db.edit.text, "9", "what was typed is kept");
    let (_, sql, params) = exec(&db.edit_tool().expect("a write"));
    assert_eq!(sql, "UPDATE \"orders\" SET \"qty\" = ?1 WHERE \"id\" = ?2");
    assert_eq!(params, json!({"1": 9, "2": 2}), "id 2, never id 3");

    // The app deletes id 2 itself: the edit goes with it.
    db.due(12.0);
    send(&mut db, Kind::Rows, 5);
    assert!(db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["id", "item", "qty"], "rows": [[3, "hat", 3]], "token": "t3"})));
    assert!(db.editing.is_none() && db.error.is_some());
    assert!(db.edit_tool().is_err());
}

/// Another table clears the rows, the token and the edit, and no edit starts until its own rows
/// answer: table A's rows never show (or are written) under table B.
#[test]
fn a_table_switch_clears_rows_and_blocks_edits() {
    let mut db = showing(json!([[7, "tote", 2]]), 3);
    db.begin_edit(0, 1);
    // A live check for orders goes out, then the person picks log.
    db.due(10.0);
    db.due(11.0);
    send(&mut db, Kind::Rows, 4);
    db.perform(Op::Table("log".into()));
    assert!(db.rows.is_none() && db.editing.is_none() && db.token.is_none());
    assert!(db.edit_tool().is_err());
    db.begin_edit(0, 1);
    assert!(db.editing.is_none() && db.error.is_some(), "nothing to edit yet");
    send(&mut db, Kind::Rows, 5);
    assert!(db.reading());
    // The orders check lands late: dropped.
    assert!(!db.answered(Kind::Rows, 4, Some(APP), &json!({"columns": ["id", "item", "qty"], "rows": [[7, "tote", 2]], "token": "t2"})));
    assert!(db.rows.is_none());
    assert!(db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["_rowid_", "line"], "rows": [[12, "hi"]], "token": "t3"})));
    assert!(!db.reading());
    db.begin_edit(0, 1);
    let (_, sql, params) = exec(&db.edit_tool().expect("a write"));
    assert_eq!((sql.as_str(), params), ("UPDATE \"log\" SET \"line\" = ?1 WHERE _rowid_ = ?2", json!({"1": "hi", "2": 12})));

    // A write's fresh read of the same table blocks edits too, until it answers.
    db.perform(Op::Exec { path: SHOP.into(), sql: "DELETE FROM log".into(), params: json!({}) });
    send(&mut db, Kind::Rows, 6);
    assert!(db.reading() && db.rows.is_some());
    db.begin_edit(0, 1);
    assert!(db.editing.is_none());
    // A page change clears the rows the same way.
    assert!(db.answered(Kind::Rows, 6, Some(APP), &json!({"columns": ["_rowid_", "line"], "rows": [[13, "yo"]], "token": "t4"})));
    db.perform(Op::Table("orders".into()));
    db.perform(Op::Page(1));
    assert!(db.rows.is_none() && db.token.is_none());
}

/// An answer asked for a database, table, page or query no longer shown is dropped, even when no
/// newer call of its kind has gone out yet.
#[test]
fn a_late_answer_for_the_old_database_is_ignored() {
    let mut db = Db::default();
    db.perform(Op::App(APP.into()));
    send(&mut db, Kind::List, 1);
    assert!(db.answered(Kind::List, 1, Some(APP), &json!([{"path": "a.db"}, {"path": "b.db"}])));
    db.perform(Op::Database("a.db".into()));
    send(&mut db, Kind::Tables, 2);
    assert!(db.answered(Kind::Tables, 2, Some(APP), &orders()));
    db.perform(Op::Table("orders".into()));
    send(&mut db, Kind::Rows, 3);
    db.perform(Op::Database("b.db".into()));
    // b's tables call is queued, not sent: a's rows still mustn't show.
    assert!(!db.answered(Kind::Rows, 3, Some(APP), &json!({"columns": ["id"], "rows": [[1]], "token": "ta"})));
    assert!(db.rows.is_none() && db.token.is_none());
    assert!(!db.reading(), "a's read doesn't hold b's edits back");
    // a's tables answering late: dropped too.
    db.take_asks();
    db.perform(Op::Database("a.db".into()));
    send(&mut db, Kind::Tables, 4);
    db.perform(Op::Database("b.db".into()));
    assert!(!db.answered(Kind::Tables, 4, Some(APP), &orders()));
    assert!(db.tables.is_empty() && !db.tables_read);

    // Back from a query to the tables: the query's answer doesn't show.
    let mut db = picked();
    db.query = TextEdit::new("SELECT 1");
    db.perform(Op::Run);
    send(&mut db, Kind::Rows, 5);
    db.perform(Op::Browse);
    assert!(!db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["1"], "rows": [[1]], "token": "t"})));
    assert!(db.rows.is_none() && db.token.is_none());
}

/// A failed read drops the token, so the next check reads the rows whole instead of answering
/// `unchanged` for rows that were never confirmed, and the pane stops saying Live.
#[test]
fn a_failed_read_clears_the_token() {
    let mut db = showing(json!([[1, "tote", 1]]), 3);
    assert_eq!(db.token.as_deref(), Some("t1"));
    db.due(10.0);
    db.due(11.0);
    send(&mut db, Kind::Rows, 4);
    assert!(db.failed(Kind::Rows, 4, Some(APP), "database is locked".into()));
    assert!(db.token.is_none());
    db.due(12.0);
    let asks = send(&mut db, Kind::Rows, 5);
    assert!(asks[0].params.get("if_changed").is_none(), "a whole read");
    // A fresh read drops the token it supersedes as soon as it is asked for.
    // The same rows again: no redraw, but the token is back and the pane says Live.
    assert!(!db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["id", "item", "qty"], "rows": [[1, "tote", 1]], "token": "t2"})));
    assert_eq!(db.token.as_deref(), Some("t2"));
    db.perform(Op::Exec { path: SHOP.into(), sql: "DELETE FROM orders".into(), params: json!({}) });
    assert!(db.token.is_none());
}

/// A call that never reached the worker isn't marked sent: no live check waits on it forever.
#[test]
fn a_failed_enqueue_leaves_rows_pending_false() {
    let mut d = Debug::default();
    d.db = picked();
    d.perform("A", DebugAction::Db(Op::Table("orders".into())));
    assert!(!d.db.rows_pending);
    assert!(d.db.out[Kind::Rows.index()].is_none());
    assert!(!d.db.reading());
}

/// A blob column, or a table keyed on one, isn't edited from the grid: `db_query` answers blobs
/// as text, which written back would change the bytes (or match no row).
#[test]
fn a_blob_cell_or_key_is_not_edited() {
    let mut db = Db::default();
    db.perform(Op::App(APP.into()));
    send(&mut db, Kind::List, 1);
    db.answered(Kind::List, 1, Some(APP), &json!([{"path": SHOP}]));
    send(&mut db, Kind::Tables, 2);
    db.answered(Kind::Tables, 2, Some(APP), &json!([
        {"name": "pics", "type": "table", "columns": [
            {"name": "id", "type": "INTEGER", "pk": 1}, {"name": "png", "type": "BLOB", "pk": 0}, {"name": "note", "type": "TEXT", "pk": 0}]},
        {"name": "hashed", "type": "table", "columns": [
            {"name": "digest", "type": "blob", "pk": 1}, {"name": "note", "type": "TEXT", "pk": 0}]},
    ]));
    db.perform(Op::Table("pics".into()));
    send(&mut db, Kind::Rows, 3);
    db.answered(Kind::Rows, 3, Some(APP), &json!({"columns": ["id", "png", "note"], "rows": [[1, "\u{89}PNG", "a"]], "token": "t"}));
    db.begin_edit(0, 1);
    assert!(db.editing.is_none() && db.error.as_deref().is_some_and(|e| e.contains("blob")));
    db.begin_edit(0, 2);
    assert!(db.editing.is_some(), "the text column next to it edits");
    db.perform(Op::Table("hashed".into()));
    send(&mut db, Kind::Rows, 4);
    db.answered(Kind::Rows, 4, Some(APP), &json!({"columns": ["digest", "note"], "rows": [["\u{1}", "a"]], "token": "t"}));
    db.begin_edit(0, 1);
    assert!(db.editing.is_none() && db.error.as_deref().is_some_and(|e| e.contains("keyed on a blob")));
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
    assert!(rt.state.debug.db.editing_at(1, 2));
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
        // The app's commits land in the WAL: its size grows, the main file's doesn't (#1865).
        "db_list" => Ok(
            json!([{"path": SHOP, "name": "shop.db", "container": "data", "bytes": 8192, "wal_bytes": if committed { 4120 } else { 0 }}]),
        ),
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
    assert_eq!(methods(), ["db_list", "db_tables", "db_query"], "the one database, its tables and the first table's rows, on their own");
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
    // The file chip's WAL size follows the commit, with the rows (#1865).
    assert_eq!(methods(), ["db_query", "db_list"]);
    assert_eq!(d.db.files.first().and_then(|f| f.wal_bytes), Some(4120));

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
    assert_eq!(calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["db_exec", "db_list", "db_tables", "db_query"]);
    assert_eq!((&calls[0].1["params"], &calls[0].1["bundle_id"]), (&json!({"1": 4, "2": 1}), &json!(APP)));
    assert!(d.db.change.as_deref().is_some_and(|c| c.starts_with("Wrote: 1 row changed")));
}

#[test]
fn the_first_table_with_rows_opens_by_itself() {
    let mut db = opened();
    // `picked` read the tables: the first, `orders`, is being read.
    assert!(matches!(&db.view, Some(View::Table { name, .. }) if name == "orders"));
    let asks = send(&mut db, Kind::Rows, 3);
    assert_eq!(asks.last().map(|a| a.method), Some("db_query"));
    // It has no rows: the next table (views are left out) is tried.
    assert!(db.answered(Kind::Rows, 3, Some(APP), &json!({"columns": ["id"], "rows": []})));
    assert!(matches!(&db.view, Some(View::Table { name, .. }) if name == "log"));
    send(&mut db, Kind::Rows, 4);
    assert!(db.answered(Kind::Rows, 4, Some(APP), &json!({"columns": ["msg"], "rows": [["hi"]], "token": "t"})));
    assert!(matches!(&db.view, Some(View::Table { name, .. }) if name == "log"));
    // Later it is the person's: an emptied table is not skipped.
    db.reload();
    send(&mut db, Kind::Rows, 5);
    db.answered(Kind::Rows, 5, Some(APP), &json!({"columns": ["msg"], "rows": [], "token": "t2"}));
    assert!(matches!(&db.view, Some(View::Table { name, .. }) if name == "log"));
}

// ----- order and fade (#4178) -------------------------------------------------------------------

fn mixed() -> Value {
    json!([
        {"path": "a.db", "bytes": 10, "readable": true, "empty": true},
        {"path": "b.db", "bytes": 20, "readable": false, "empty": null},
        {"path": "c.db", "bytes": 30, "readable": true, "empty": false},
        {"path": "d.db", "bytes": 40, "readable": true, "empty": false},
    ])
}

#[test]
fn databases_list_with_rows_first_then_empty_then_unreadable() {
    let found = files(&mixed());
    assert_eq!(found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["c.db", "d.db", "a.db", "b.db"]);
    assert_eq!(found.iter().map(|f| f.rank().faded()).collect::<Vec<_>>(), [false, false, true, true]);
    assert_eq!(found.iter().map(DbFile::rank).collect::<Vec<_>>(), [Rank::Usable, Rank::Usable, Rank::Empty, Rank::Unreadable]);
}

/// Pin: an answer without the new fields (an older server) keeps its order with nothing faded.
#[test]
fn an_older_server_keeps_its_order_and_fades_nothing() {
    let found = files(&json!([{"path": "z.db", "bytes": 1}, {"path": "m.db", "bytes": 2}, {"path": "a.db", "bytes": 3}]));
    assert_eq!(found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["z.db", "m.db", "a.db"]);
    assert!(found.iter().all(|f| !f.rank().faded() && f.readable.is_none() && f.empty.is_none()));
}

#[test]
fn the_database_shown_is_a_usable_one_and_a_failed_open_moves_it_last() {
    let mut db = Db::default();
    db.perform(Op::App(APP.into()));
    send(&mut db, Kind::List, 1);
    // The biggest and the one with a WAL are unreadable or empty: the usable one is still shown.
    db.answered(
        Kind::List,
        1,
        Some(APP),
        &json!([
            {"path": "big.db", "bytes": 9000, "wal_bytes": 4, "readable": false},
            {"path": "empty.db", "bytes": 8000, "readable": true, "empty": true},
            {"path": "used.db", "bytes": 100, "readable": true, "empty": false},
        ]),
    );
    assert_eq!(db.path.as_deref(), Some("used.db"));
    assert_eq!(db.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["used.db", "empty.db", "big.db"]);

    // A server that doesn't say `readable`: opening one that fails moves it last, with the reason.
    let mut old = Db::default();
    old.perform(Op::App(APP.into()));
    send(&mut old, Kind::List, 1);
    old.answered(Kind::List, 1, Some(APP), &json!([{"path": "a.db", "bytes": 9000}, {"path": "b.db", "bytes": 100}]));
    assert_eq!(old.path.as_deref(), Some("a.db"));
    send(&mut old, Kind::Tables, 2);
    assert!(old.failed(Kind::Tables, 2, Some(APP), "file is not a database".into()));
    assert_eq!(old.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b.db", "a.db"]);
    assert_eq!(old.files[1].reason.as_deref(), Some("file is not a database"));
    assert_eq!(old.path.as_deref(), Some("a.db"), "still the one shown: the selection stays");
    // A relist from the same server keeps it there.
    old.reload();
    send(&mut old, Kind::List, 3);
    old.answered(Kind::List, 3, Some(APP), &json!([{"path": "a.db", "bytes": 9000}, {"path": "b.db", "bytes": 100}]));
    assert_eq!(old.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b.db", "a.db"]);
}
