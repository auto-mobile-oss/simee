//! The Database pane (#185, #1852): an app's SQLite databases on both platforms, through the API's
//! `db_*` methods on the debug panel's slow lane ([`crate::debug`]; Android's calls are adb round
//! trips), never on the UI thread.
//!
//! - **App, databases, tables, rows:** pick an app (`apps`); its databases are listed
//!   (`db_list`), a database's tables and views read (`db_tables`), and a table's rows paged
//!   [`PAGE`] at a time through `db_query` (one row past the page asked for says whether there is
//!   a next one).
//! - **Query box:** what is typed runs read-only through `db_query`, its error shown under the
//!   box. Write… sends the same SQL through `db_exec`, only after the confirmation sheet says yes.
//! - **Cell edits:** a table's cell edits in place; Save asks through the same sheet, then runs one
//!   `UPDATE … SET column = ?1 WHERE <primary key or rowid> = …` with the values bound
//!   ([`Db::edit_tool`]). A view's cells aren't edited.
//! - **Live:** while the pane is on screen, the rows shown are asked again at most every
//!   [`INTERVAL`] with `if_changed` and the last `token`, one call at a time; an `unchanged` answer
//!   (or the same rows again) changes nothing and doesn't redraw ([`Db::answered`]).
//!
//! The model queues what it needs ([`Db::take_asks`]); [`crate::debug::Debug`] sends each on the
//! slow lane and says which submission it was ([`Db::sent`]), so only the newest answer of each
//! kind applies.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::State;
use crate::debug::{Debug, DebugAction, act};
use crate::tools::Tool;

/// A table's rows per page.
pub const PAGE: usize = 50;
/// The most rows the query box shows.
pub const QUERY_LIMIT: usize = 200;
/// Seconds from one live check to the next, at the least.
pub const INTERVAL: f64 = 1.0;

/// What the sheet adds to a write's question.
pub const WRITES: &str = "It writes the app's live database through SQLite's own locking: the running app reads the rows on its \
                          next query, but its caches (Room observers, Core Data objects) don't see the change. This can't be undone.";

// ----- model ------------------------------------------------------------------------------------

/// What a `db_*` call is for: each kind's newest submission is the one whose answer applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `db_list`: the app's databases.
    List,
    /// `db_tables`: the database's tables and views.
    Tables,
    /// `db_query`: the rows shown (a table's page or the query box's), live checks included.
    Rows,
    /// `db_exec`: a confirmed write.
    Exec,
}

impl Kind {
    fn index(self) -> usize {
        self as usize
    }
}

/// A call the pane needs made.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub kind: Kind,
    pub method: &'static str,
    pub params: Value,
}

/// A press in the pane, performed with the device in [`crate::debug::Debug::perform`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    App(String),
    /// A database, by the path `db_list` gave.
    Database(String),
    Table(String),
    /// A page of the table shown, from 0.
    Page(usize),
    /// Runs the query box read-only.
    Run,
    /// Back from the query's result to the table.
    Browse,
    /// A write the confirmation sheet said yes to.
    Exec {
        path: String,
        sql: String,
        params: Value,
    },
}

/// One database `db_list` found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DbFile {
    pub path: String,
    pub name: String,
    /// `data` or an app group's id.
    pub container: String,
    pub bytes: u64,
    pub wal_bytes: Option<u64>,
}

/// A `db_list` answer.
pub fn files(v: &Value) -> Vec<DbFile> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let path = f["path"].as_str()?.to_owned();
            Some(DbFile {
                name: f["name"].as_str().map_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_owned(), str::to_owned),
                container: f["container"].as_str().unwrap_or_default().to_owned(),
                bytes: f["bytes"].as_u64().unwrap_or(0),
                wal_bytes: f["wal_bytes"].as_u64(),
                path,
            })
        })
        .collect()
}

/// One column of a table, as `db_tables` describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: String,
    /// Its place in the primary key, from 1; 0: not in it.
    pub pk: u64,
}

/// A table or view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub name: String,
    /// `table` or `view`.
    pub ty: String,
    pub columns: Vec<Column>,
}

impl Table {
    pub fn is_view(&self) -> bool {
        self.ty == "view"
    }

    /// The primary key's columns in key order; empty: the table has none (its rowid is the key).
    pub fn key(&self) -> Vec<&str> {
        let mut pk: Vec<&Column> = self.columns.iter().filter(|c| c.pk > 0).collect();
        pk.sort_by_key(|c| c.pk);
        pk.into_iter().map(|c| c.name.as_str()).collect()
    }
}

/// A `db_tables` answer.
pub fn tables(v: &Value) -> Vec<Table> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(Table {
                name: t["name"].as_str()?.to_owned(),
                ty: t["type"].as_str().unwrap_or("table").to_owned(),
                columns: t["columns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        Some(Column {
                            name: c["name"].as_str()?.to_owned(),
                            ty: c["type"].as_str().unwrap_or_default().to_owned(),
                            pk: c["pk"].as_u64().or_else(|| c["pk"].as_bool().map(u64::from)).unwrap_or(0),
                        })
                    })
                    .collect(),
            })
        })
        .collect()
}

/// A `db_query` answer's rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// There were more than the limit.
    pub truncated: bool,
}

impl Rows {
    pub fn of(v: &Value) -> Rows {
        Rows {
            columns: v["columns"].as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or_default().to_owned()).collect(),
            rows: v["rows"].as_array().into_iter().flatten().map(|r| r.as_array().cloned().unwrap_or_default()).collect(),
            truncated: v["truncated"] == true,
        }
    }
}

/// What the rows shown are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Table { name: String, page: usize },
    Query { sql: String },
}

/// `name` as an SQL identifier.
pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The column a table with no primary key is edited by.
pub const ROWID: &str = "_rowid_";

/// A cell as one line: text as it is, null as `NULL`, numbers as JSON prints them.
pub fn shown(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// What a cell's field holds when its edit starts.
fn edit_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => shown(v),
    }
}

/// `text` as the value a column of declared type `ty` gets: `NULL` is null; a whole number or a
/// real is a number where the column's affinity is numeric; anything else is text.
pub fn cell_value(ty: &str, text: &str) -> Value {
    let t = text.trim();
    if t.eq_ignore_ascii_case("null") {
        return Value::Null;
    }
    let ty = ty.to_ascii_uppercase();
    let numeric = ty.contains("INT") || ty.contains("REAL") || ty.contains("FLOA") || ty.contains("DOUBLE") || ty.contains("NUM");
    if numeric {
        if let Ok(n) = t.parse::<i64>() {
            return json!(n);
        }
        if let Some(f) = t.parse::<f64>().ok().filter(|f| f.is_finite()) {
            return json!(f);
        }
    }
    json!(text)
}

/// The Database pane's state, for the device the window shows.
#[derive(Default)]
pub struct Db {
    /// The device's apps (`apps`), the picker.
    pub apps: Vec<String>,
    pub app: Option<String>,
    pub files: Vec<DbFile>,
    /// `db_list` has answered for the app.
    pub listed: bool,
    /// The database shown, by its path.
    pub path: Option<String>,
    pub tables: Vec<Table>,
    pub tables_read: bool,
    pub view: Option<View>,
    pub rows: Option<Rows>,
    /// The last `db_query` answer's token, which the next live check sends as `if_changed`.
    pub token: Option<String>,
    pub query: TextEdit,
    /// Why the query box's last query failed.
    pub query_error: Option<String>,
    /// The cell being edited: its row and column in [`Db::rows`].
    pub editing: Option<(usize, usize)>,
    pub edit: TextEdit,
    /// What the last write did.
    pub change: Option<String>,
    pub error: Option<String>,
    /// Calls waiting to be sent.
    asks: Vec<Ask>,
    /// Each kind's newest submission: only its answer applies.
    out: [Option<u64>; 4],
    /// A rows call is out: the next live check waits for it.
    rows_pending: bool,
    /// When the last live check was asked for (or the rows last read), in the window's clock.
    last_check: Option<f64>,
}

impl Db {
    pub fn clear(&mut self) {
        *self = Db::default();
    }

    fn ask(&mut self, kind: Kind, method: &'static str, mut params: Value) {
        if let Some(app) = &self.app {
            params["bundle_id"] = json!(app);
        }
        self.asks.push(Ask { kind, method, params });
    }

    /// The calls waiting, oldest first.
    pub fn take_asks(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.asks)
    }

    /// The call of `kind` went out as submission `seq`.
    pub fn sent(&mut self, kind: Kind, seq: u64) {
        self.out[kind.index()] = Some(seq);
        if kind == Kind::Rows {
            self.rows_pending = true;
        }
    }

    fn current(&self, kind: Kind, seq: u64, app: Option<&str>) -> bool {
        self.out[kind.index()] == Some(seq) && app.is_some() && self.app.as_deref() == app
    }

    /// Everything the pane shows asked again (Reload, or the pane coming on screen).
    pub fn reload(&mut self) {
        let Some(_) = &self.app else { return };
        self.ask(Kind::List, "db_list", json!({}));
        if let Some(path) = self.path.clone() {
            self.ask(Kind::Tables, "db_tables", json!({"path": path}));
            self.ask_rows(false);
        }
    }

    pub fn perform(&mut self, op: Op) {
        match op {
            Op::App(app) => {
                let (apps, query) = (std::mem::take(&mut self.apps), std::mem::take(&mut self.query));
                *self = Db { apps, query, app: Some(app), ..Db::default() };
                self.ask(Kind::List, "db_list", json!({}));
            }
            Op::Database(path) => self.pick_database(path),
            Op::Table(name) => {
                self.view = Some(View::Table { name, page: 0 });
                self.ask_rows(false);
            }
            Op::Page(page) => {
                if let Some(View::Table { page: p, .. }) = &mut self.view {
                    *p = page;
                    self.ask_rows(false);
                }
            }
            Op::Run => {
                let sql = self.query.text.trim().to_owned();
                if sql.is_empty() {
                    self.query_error = Some("type a query to run".into());
                    return;
                }
                if self.path.is_none() {
                    self.query_error = Some("pick a database first".into());
                    return;
                }
                self.query_error = None;
                self.view = Some(View::Query { sql });
                self.ask_rows(false);
            }
            Op::Browse => {
                self.view = None;
                self.rows = None;
                self.token = None;
                self.editing = None;
                self.query_error = None;
            }
            Op::Exec { path, sql, params } => {
                if self.path.as_deref() != Some(path.as_str()) {
                    self.error = Some("the database changed since the write was asked for: nothing was written".into());
                    return;
                }
                self.editing = None;
                self.change = None;
                self.error = None;
                self.ask(Kind::Exec, "db_exec", json!({"path": path, "sql": sql, "params": params}));
                // Behind it on the same lane: what the write did to the tables and the rows shown.
                self.ask(Kind::Tables, "db_tables", json!({"path": path}));
                self.ask_rows(false);
            }
        }
    }

    fn pick_database(&mut self, path: String) {
        self.path = Some(path.clone());
        self.tables.clear();
        self.tables_read = false;
        self.view = None;
        self.rows = None;
        self.token = None;
        self.editing = None;
        self.change = None;
        self.query_error = None;
        self.ask(Kind::Tables, "db_tables", json!({"path": path}));
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|t| t.name == name)
    }

    /// The SQL and limit of the rows shown.
    pub fn view_sql(&self) -> Option<(String, usize)> {
        match self.view.as_ref()? {
            View::Table { name, page } => {
                // A table with no primary key is edited by its rowid, so it is read with it.
                let rowid = self.table(name).is_some_and(|t| !t.is_view() && t.key().is_empty());
                let sel = if rowid { format!("_rowid_ AS {}, *", ident(ROWID)) } else { "*".into() };
                // One row past the page: `truncated` then says there is a next one.
                Some((format!("SELECT {sel} FROM {} LIMIT {} OFFSET {}", ident(name), PAGE + 1, page * PAGE), PAGE))
            }
            View::Query { sql } => Some((sql.clone(), QUERY_LIMIT)),
        }
    }

    /// Asks for the rows shown: afresh, or (`check`) as a live check with the last token.
    fn ask_rows(&mut self, check: bool) {
        let (Some(path), Some((sql, limit))) = (self.path.clone(), self.view_sql()) else { return };
        let mut p = json!({"path": path, "sql": sql, "limit": limit});
        if check {
            if let Some(token) = &self.token {
                p["if_changed"] = json!(token);
            }
        } else {
            // A fresh read: the next check counts from its answer.
            self.last_check = None;
        }
        self.ask(Kind::Rows, "db_query", p);
    }

    /// While the pane is on screen: asks for a live check of the rows shown once [`INTERVAL`] has
    /// passed since the last, one at a time. The seconds until the next, or `None` with nothing shown.
    pub fn due(&mut self, now: f64) -> Option<f64> {
        self.view.as_ref()?;
        self.path.as_ref()?;
        if self.rows_pending {
            return Some(INTERVAL);
        }
        let Some(last) = self.last_check else {
            // The rows were just read: the first check is an interval from now.
            self.last_check = Some(now);
            return Some(INTERVAL);
        };
        if now < last + INTERVAL {
            return Some(last + INTERVAL - now);
        }
        self.last_check = Some(now);
        self.ask_rows(true);
        Some(INTERVAL)
    }

    /// Applies an answer to submission `seq` of `kind` for `app`; returns whether anything shown
    /// changed (an `unchanged` check, the same rows again or a superseded answer: no redraw).
    pub fn answered(&mut self, kind: Kind, seq: u64, app: Option<&str>, v: &Value) -> bool {
        if kind == Kind::Rows && self.out[kind.index()] == Some(seq) {
            self.rows_pending = false;
        }
        if !self.current(kind, seq, app) {
            return false;
        }
        match kind {
            Kind::List => {
                self.files = files(v);
                self.listed = true;
                self.error = None;
                if let Some(path) = &self.path
                    && !self.files.iter().any(|f| f.path == *path)
                {
                    self.path = None;
                    self.view = None;
                    self.rows = None;
                }
                // One database: it is the one shown.
                if self.path.is_none()
                    && let [only] = self.files.as_slice()
                {
                    let path = only.path.clone();
                    self.pick_database(path);
                }
                true
            }
            Kind::Tables => {
                self.tables = tables(v);
                self.tables_read = true;
                if let Some(View::Table { name, .. }) = &self.view
                    && self.table(name).is_none()
                {
                    self.view = None;
                    self.rows = None;
                }
                true
            }
            Kind::Rows => {
                if let Some(t) = v["token"].as_str() {
                    self.token = Some(t.to_owned());
                }
                if v["unchanged"] == true {
                    return false;
                }
                if matches!(self.view, Some(View::Query { .. })) {
                    self.query_error = None;
                }
                let rows = Rows::of(v);
                if self.rows.as_ref() == Some(&rows) {
                    return false;
                }
                if self.editing.is_some_and(|(r, c)| r >= rows.rows.len() || c >= rows.columns.len()) {
                    self.editing = None;
                }
                self.rows = Some(rows);
                true
            }
            Kind::Exec => {
                self.change = Some(change_line(v));
                true
            }
        }
    }

    /// A failed call of `kind`: the query box's error under it, the rest above the rows.
    pub fn failed(&mut self, kind: Kind, seq: u64, app: Option<&str>, e: String) -> bool {
        if kind == Kind::Rows && self.out[kind.index()] == Some(seq) {
            self.rows_pending = false;
        }
        if !self.current(kind, seq, app) {
            return false;
        }
        if kind == Kind::Rows && matches!(self.view, Some(View::Query { .. })) {
            self.query_error = Some(e);
            self.rows = None;
        } else {
            self.error = Some(e);
        }
        true
    }

    /// Starts editing a cell of the rows shown.
    pub fn begin_edit(&mut self, row: usize, col: usize) {
        let v = self.rows.as_ref().and_then(|r| r.rows.get(row)?.get(col).cloned()).unwrap_or(Value::Null);
        self.edit = TextEdit::new(edit_text(&v));
        self.editing = Some((row, col));
    }

    /// Whether the rows shown are a table's, whose cells edit.
    pub fn editable(&self) -> bool {
        matches!(&self.view, Some(View::Table { name, .. }) if self.table(name).is_some_and(|t| !t.is_view()))
    }

    /// The write the cell being edited asks for, as the tool the confirmation sheet asks about.
    pub fn edit_tool(&self) -> Result<Tool, String> {
        let (r, c) = self.editing.ok_or("no cell is being edited")?;
        let Some(View::Table { name, .. }) = &self.view else { return Err("only a table's cells are edited".into()) };
        let table = self.table(name).ok_or_else(|| format!("{name} is no longer in the database: Reload"))?;
        if table.is_view() {
            return Err(format!("{name} is a view: write to its table"));
        }
        let path = self.path.clone().ok_or("no database is shown")?;
        let rows = self.rows.as_ref().ok_or("no rows are shown")?;
        let column = rows.columns.get(c).ok_or("the rows changed under the edit: Reload")?;
        let row = rows.rows.get(r).ok_or("the rows changed under the edit: Reload")?;
        let key = table.key();
        let key: Vec<&str> = if key.is_empty() { vec![ROWID] } else { key };
        if column == ROWID {
            return Err("the rowid isn't edited".into());
        }
        let ty = table.columns.iter().find(|col| col.name == *column).map_or("", |col| col.ty.as_str());
        let value = cell_value(ty, &self.edit.text);
        let mut params = serde_json::Map::new();
        params.insert("1".into(), value.clone());
        let (mut clauses, mut named) = (Vec::new(), Vec::new());
        for (i, k) in key.iter().enumerate() {
            let at = rows.columns.iter().position(|col| col == k).ok_or_else(|| format!("the rows don't carry {k}: Reload"))?;
            let n = i + 2;
            let lhs = if *k == ROWID { "_rowid_".to_owned() } else { ident(k) };
            clauses.push(format!("{lhs} = ?{n}"));
            let v = row.get(at).cloned().unwrap_or(Value::Null);
            named.push(format!("{k} {}", shown(&v)));
            params.insert(n.to_string(), v);
        }
        let sql = format!("UPDATE {} SET {} = ?1 WHERE {}", ident(name), ident(column), clauses.join(" AND "));
        Ok(write_tool(
            "db-edit",
            format!("Set {column}"),
            format!("Set {column} to {} in {name} where {}: {sql}", shown(&value), named.join(", ")),
            Op::Exec { path, sql, params: Value::Object(params) },
        ))
    }

    /// The query box's SQL as a write, as the tool the confirmation sheet asks about.
    pub fn write_tool(&self) -> Result<Tool, String> {
        let sql = self.query.text.trim().to_owned();
        if sql.is_empty() {
            return Err("type the SQL to write".into());
        }
        let path = self.path.clone().ok_or("pick a database first")?;
        let name = self.files.iter().find(|f| f.path == path).map_or(path.as_str(), |f| f.name.as_str());
        Ok(write_tool(
            "db-write",
            "Write to the database".into(),
            format!("Run on {name}: {sql}"),
            Op::Exec { path: path.clone(), sql, params: json!({}) },
        ))
    }
}

fn write_tool(key: &str, label: String, about: String, op: Op) -> Tool {
    let mut tool = Tool::new("db_exec", key, label).about(about).acts(DebugAction::Db(op));
    (tool.destructive, tool.consequence) = (true, WRITES);
    tool
}

/// A `db_exec` answer as one line.
pub fn change_line(v: &Value) -> String {
    let n = v["changes"].as_u64().unwrap_or(0);
    let mut line = format!("Wrote: {n} {} changed", if n == 1 { "row" } else { "rows" });
    if v["app"] == "stopped" {
        line.push_str("; the app was stopped first");
    } else if v["running"] == true {
        line.push_str("; the running app reads it on its next query");
    }
    if let Some(note) = v["note"].as_str().filter(|n| !n.is_empty()) {
        line.push_str(". ");
        line.push_str(note);
    }
    line
}

/// A size in bytes as the pane shows it.
fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1u32 << 20)),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

// ----- view -------------------------------------------------------------------------------------

fn slug(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn section(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

fn chip(key: String, label: &str, on: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .checked(on)
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::MONO_CAPTION).color(t.text))
}

fn button(key: &str, label: &str, help: &str, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(help.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

fn op(o: Op) -> impl Fn(&mut State) + 'static {
    act::<State>(DebugAction::Db(o))
}

/// Save on the cell being edited: asks first through the confirmation sheet.
fn save_edit(s: &mut State) {
    match s.debug.db.edit_tool() {
        Ok(tool) => crate::palette::confirm(s, &tool),
        Err(e) => s.debug.db.error = Some(e),
    }
}

/// Write… on the query box: asks first through the confirmation sheet.
fn write_query(s: &mut State) {
    match s.debug.db.write_tool() {
        Ok(tool) => crate::palette::confirm(s, &tool),
        Err(e) => s.debug.db.query_error = Some(e),
    }
}

fn edit_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => save_edit(s),
        Key::Escape => s.debug.db.editing = None,
        _ => return false,
    }
    true
}

fn field(edit: &TextEdit, key: &str, label: String, t: Theme) -> El {
    rune::text_input(edit, type_::MONO_CAPTION)
        .key(key.to_owned())
        .label(label)
        .color(t.text)
        .grow(1.0)
        .min_w(0.0)
        .px(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .border(1.0, tok::accent(0, true))
}

/// The rows shown, as a grid: a header of column names, then a row per result row.
fn grid(db: &Db, rows: &Rows, t: Theme) -> El {
    let editable = db.editable();
    let mut c = col().key("db-rows").w_full().gap(1.0);
    let mut head = row().key("db-head").w_full().gap(4.0).h(22.0).center_y();
    for (i, name) in rows.columns.iter().enumerate() {
        head = head.child(
            text(name.clone())
                .key(format!("db-col-{i}"))
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary)
                .truncate()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0),
        );
    }
    c = c.child(head);
    for (r, cells) in rows.rows.iter().enumerate() {
        let mut line = row().key(format!("db-row-{r}")).w_full().gap(4.0).h(22.0).center_y().radius(radius::SM);
        for (i, v) in cells.iter().enumerate() {
            let key = format!("db-cell-{r}-{i}");
            if db.editing == Some((r, i)) {
                let label = format!("{} value", rows.columns.get(i).map_or("", String::as_str));
                line = line.child(
                    field(&db.edit, "db-edit", label, t)
                        .single_line()
                        .w(0.0)
                        .on_edit(|s: &mut State| &mut s.debug.db.edit)
                        .on_input_key(edit_key),
                );
                continue;
            }
            let value = shown(v);
            let mut cell = text(value.clone())
                .key(key)
                .font(type_::MONO_CAPTION)
                .color(if v.is_null() { t.text_secondary } else { t.text })
                .truncate()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .help(value);
            let rowid = rows.columns.get(i).is_some_and(|c| c == ROWID);
            if editable && !rowid {
                cell = cell.role("button").hover(t.hover).radius(radius::SM).on_press(move |s: &mut State| s.debug.db.begin_edit(r, i));
            }
            line = line.child(cell);
        }
        c = c.child(line);
    }
    if db.editing.is_some() {
        c = c.child(
            row().gap(6.0).child(button("db-edit-save", "Save…", "Write the cell, after asking (Enter)", t, save_edit)).child(button(
                "db-edit-cancel",
                "Cancel",
                "Leave it as it is (Esc)",
                t,
                |s| s.debug.db.editing = None,
            )),
        );
    }
    c
}

/// The Database pane: the app picker, the app's databases, the chosen one's tables, the rows of
/// the table (or query) shown, and the query box.
pub fn database(d: &Debug, t: Theme) -> El {
    let db = &d.db;
    let mut c = col().key("panel-database").w_full().gap(6.0);
    let about = if d.android {
        "SQLite databases in the app's data directory, live (a debuggable build: read through run-as). Pick an app:"
    } else {
        "SQLite databases in the app's data and app-group containers, live. Pick an app:"
    };
    c = c.child(text(about).key("db-about").font(type_::LABEL).color(t.text_secondary).wrap());
    let mut chips = row().key("db-apps").w_full().gap(4.0).flex_wrap();
    let apps = crate::prefs_pane::picker_order(&db.apps);
    for app in apps.iter().take(60) {
        let on = db.app.as_deref() == Some(app.as_str());
        chips = chips.child(chip(format!("db-app-{app}"), app, on, t, op(Op::App(app.clone()))));
    }
    if apps.is_empty() {
        chips = chips.child(note("db-no-apps", "No apps listed yet", t));
    }
    c = c.child(chips);
    let Some(app) = &db.app else { return c };
    c = c.child(section(&app.to_uppercase(), t));
    if let Some(e) = &db.error {
        c = c.child(text(e.clone()).key("db-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(line) = &db.change {
        c = c.child(text(line.clone()).key("db-change").font(type_::LABEL).color(t.text).wrap());
    }
    if !db.listed {
        return c.child(note("db-listing", "Looking for databases…", t));
    }
    if db.files.is_empty() {
        return c.child(note("db-none", "No SQLite databases in this app's containers", t));
    }
    let mut picker = row().key("db-files").w_full().gap(4.0).flex_wrap();
    for (i, f) in db.files.iter().enumerate() {
        let on = db.path.as_deref() == Some(f.path.as_str());
        let wal = f.wal_bytes.map(|w| format!(" + {} WAL", size(w))).unwrap_or_default();
        let label = format!("{} · {}{wal}", f.name, size(f.bytes));
        picker = picker.child(chip(format!("db-file-{i}"), &label, on, t, op(Op::Database(f.path.clone()))).help(format!(
            "{} ({})",
            f.path,
            if f.container.is_empty() { "data" } else { &f.container }
        )));
    }
    c = c.child(picker);
    if db.path.is_none() {
        return c.child(note("db-pick", "Pick a database", t));
    }
    if !db.tables_read {
        return c.child(note("db-tables-reading", "Reading its tables…", t));
    }
    let mut list = row().key("db-tables").w_full().gap(4.0).flex_wrap();
    let shown_table = match &db.view {
        Some(View::Table { name, .. }) => Some(name.as_str()),
        _ => None,
    };
    for table in &db.tables {
        let label = if table.is_view() { format!("{} (view)", table.name) } else { table.name.clone() };
        let on = shown_table == Some(table.name.as_str());
        list = list.child(chip(format!("db-table-{}", slug(&table.name)), &label, on, t, op(Op::Table(table.name.clone()))));
    }
    if db.tables.is_empty() {
        list = list.child(note("db-no-tables", "No tables", t));
    }
    c = c.child(list);

    // The query box: read-only Run, and Write… behind the confirmation sheet.
    c = c.child(
        field(&db.query, "db-query", "SQL query".into(), t)
            .placeholder("SELECT … (read-only; Write… to change rows)", t.text_secondary)
            .w_full()
            .min_h(44.0)
            .py(4.0)
            .on_edit(|s: &mut State| &mut s.debug.db.query)
            .on_input_key(|s: &mut State, k: &KeyEvent, _: &mut Tx| {
                if k.key == Key::Enter && (k.mods.cmd || k.mods.ctrl) {
                    s.actions.push(crate::Action::Debug(DebugAction::Db(Op::Run)));
                    return true;
                }
                false
            }),
    );
    let mut bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(button("db-run", "Run", "Run the query read-only (⌘↩)", t, op(Op::Run)))
        .child(button("db-write", "Write…", "Run the SQL as a write, after asking", t, write_query));
    if matches!(db.view, Some(View::Query { .. })) {
        bar = bar.child(button("db-browse", "Tables", "Back to the tables", t, op(Op::Browse)));
    }
    c = c.child(bar);
    if let Some(e) = &db.query_error {
        c = c.child(text(e.clone()).key("db-query-error").font(type_::MONO_CAPTION).color(tok::accent(2, true)).wrap());
    }

    let Some(view) = &db.view else {
        return c.child(note("db-pick-table", "Pick a table, or run a query", t));
    };
    let title = match view {
        View::Table { name, page } => {
            let first = page * PAGE + 1;
            let n = db.rows.as_ref().map_or(0, |r| r.rows.len());
            if n == 0 { format!("{name}: no rows") } else { format!("{name}: rows {first}–{}", first + n - 1) }
        }
        View::Query { .. } => match &db.rows {
            Some(r) if r.truncated => format!("Query: the first {} rows", r.rows.len()),
            Some(r) => format!("Query: {} {}", r.rows.len(), if r.rows.len() == 1 { "row" } else { "rows" }),
            None => "Query".into(),
        },
    };
    let live = if db.token.is_some() { "Live" } else { "Reading…" };
    let mut head = row()
        .w_full()
        .gap(6.0)
        .pt(4.0)
        .center_y()
        .child(text(title).key("db-view-title").font(type_::LABEL).color(t.text).grow(1.0).truncate().min_w(0.0))
        .child(el().size(7.0, 7.0).radius(3.5).fill(if db.token.is_some() { tok::accent(4, true) } else { t.text_secondary.alpha(0.5) }))
        .child(text(live).key("db-live").font(type_::MONO_CAPTION).color(t.text_secondary));
    if let View::Table { page, .. } = view {
        let page = *page;
        if page > 0 {
            head = head.child(button("db-prev", "‹", "The previous page", t, op(Op::Page(page - 1))));
        }
        if db.rows.as_ref().is_some_and(|r| r.truncated) {
            head = head.child(button("db-next", "›", "The next page", t, op(Op::Page(page + 1))));
        }
    }
    c = c.child(head);
    match &db.rows {
        Some(rows) if !rows.columns.is_empty() => c = c.child(grid(db, rows, t)),
        Some(_) => c = c.child(note("db-empty", "No rows", t)),
        None => {}
    }
    if db.editable() && db.rows.as_ref().is_some_and(|r| !r.rows.is_empty()) && db.editing.is_none() {
        c = c.child(note("db-edit-hint", "Press a cell to edit it; Save asks before it writes.", t));
    }
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// The pane's demo data, for its `pane-database` scenes: a picked app with two databases, the
/// first's tables, and a page of one table's rows.
pub fn demo(d: &mut Debug, android: bool) {
    let app = if android { "com.example.shop" } else { "com.example.Shop" };
    let (main, cache) = if android {
        (format!("data/user/0/{app}/databases/shop.db"), format!("data/user/0/{app}/databases/cache.db"))
    } else {
        (
            "Containers/Data/Application/5B0E/Library/Application Support/Shop.sqlite".to_owned(),
            "Containers/Data/Application/5B0E/Library/Caches/cache.db".to_owned(),
        )
    };
    let db = &mut d.db;
    db.apps = vec![app.into(), "com.example.notes".into(), if android { "com.android.settings" } else { "com.apple.Preferences" }.into()];
    db.app = Some(app.into());
    db.files = files(&json!([
        {"path": main, "name": main.rsplit('/').next(), "container": "data", "bytes": 98_304, "wal_bytes": 32_992},
        {"path": cache, "name": "cache.db", "container": "data", "bytes": 16_384},
    ]));
    db.listed = true;
    db.path = Some(main);
    db.tables = tables(&json!([
        {"name": "orders", "type": "table", "sql": "CREATE TABLE orders (…)", "columns": [
            {"name": "id", "type": "INTEGER", "not_null": false, "default": null, "pk": 1},
            {"name": "item", "type": "TEXT", "not_null": true, "default": null, "pk": 0},
            {"name": "qty", "type": "INTEGER", "not_null": true, "default": "1", "pk": 0},
            {"name": "total", "type": "REAL", "not_null": false, "default": null, "pk": 0},
        ]},
        {"name": "customers", "type": "table", "sql": "CREATE TABLE customers (…)", "columns": [
            {"name": "email", "type": "TEXT", "not_null": true, "default": null, "pk": 1},
            {"name": "name", "type": "TEXT", "not_null": false, "default": null, "pk": 0},
        ]},
        {"name": "order_totals", "type": "view", "sql": "CREATE VIEW order_totals AS …", "columns": [
            {"name": "item", "type": "TEXT", "pk": 0}, {"name": "sum", "type": "", "pk": 0},
        ]},
    ]));
    db.tables_read = true;
    db.view = Some(View::Table { name: "orders".into(), page: 0 });
    db.rows = Some(Rows::of(&json!({
        "columns": ["id", "item", "qty", "total"],
        "rows": [[1, "Canvas tote", 2, 38.0], [2, "Wool socks", 3, 27.5], [3, "Rain jacket", 1, 129.0],
                 [4, "Sun hat", 1, null], [5, "Water bottle", 2, 24.0]],
        "truncated": false,
    })));
    db.token = Some("db=98304 131 2026-12-04\nwal=32992".into());
}

/// `pane-database-query`: the query box's result, and a failed query's error under the box.
pub fn query_scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Database, false, true);
    let db = &mut s.debug.db;
    db.query = TextEdit::new("SELECT item, sum(total) AS spent FROM orders GROUP BY item ORDER BY spent DESC");
    db.view = Some(View::Query { sql: db.query.text.clone() });
    db.rows = Some(Rows::of(&json!({
        "columns": ["item", "spent"],
        "rows": [["Rain jacket", 129.0], ["Canvas tote", 38.0], ["Wool socks", 27.5], ["Water bottle", 24.0]],
        "truncated": false,
    })));
}

/// `pane-database-query-error`: a query refused, its error shown inline under the box.
pub fn query_error_scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Database, true, true);
    let db = &mut s.debug.db;
    db.query = TextEdit::new("DELETE FROM orders WHERE qty = 0");
    db.view = Some(View::Query { sql: db.query.text.clone() });
    db.rows = None;
    db.query_error = Some("Runtime error near line 1: attempt to write a readonly database (8)".into());
}

/// `pane-database-edit`: a cell edited in place.
pub fn edit_scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Database, false, true);
    s.debug.db.begin_edit(1, 2);
    s.debug.db.edit = TextEdit::new("4");
}

/// `pane-database-confirm`: Save asking through the confirmation sheet.
pub fn confirm_scene(s: &mut State) {
    edit_scene(s);
    if let Ok(tool) = s.debug.db.edit_tool() {
        crate::palette::confirm(s, &tool);
    }
}

pub static SCENES: [crate::Scene; 4] = [
    ("pane-database-query", query_scene),
    ("pane-database-query-error", query_error_scene),
    ("pane-database-edit", edit_scene),
    ("pane-database-confirm", confirm_scene),
];

#[cfg(test)]
mod tests;
