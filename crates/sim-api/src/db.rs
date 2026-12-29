//! An app's SQLite databases on both platforms (#185): `db_list` finds them (Room, Core Data
//! stores, GRDB, raw SQLite), `db_tables` lists a database's tables and views with their columns,
//! `db_query` reads (read-only, with a row limit) and `db_exec` writes. Every one runs the
//! platform's own `sqlite3`: the host's on iOS, against the app's containers in the device's
//! data directory; the guest's on Android, as the app's own uid through `run-as` (a debuggable
//! build), as the prefs and file methods reach an app's data.
//!
//! - **Paths** are the file methods' (`ls`, `read`): relative to the device's data directory on
//!   iOS (`Containers/Data/Application/<uuid>/…`, or an app group's container the app is entitled
//!   to), to the device's `/` on Android (`data/user/0/<package>/…`, `data/data/<package>/…`).
//!   Each must be in one of `bundle_id`'s containers; `..` and anything a symlink takes out of the
//!   container are refused, on the host before anything runs and again in the script.
//! - **Reads** open the live database read-only (`-readonly` and `PRAGMA query_only`), so SQLite's
//!   own locking, which the app's process shares (the host's on iOS, the guest's kernel on
//!   Android), makes them consistent with a running app's writes, WAL included. `snapshot: true`
//!   reads a copy instead and holds no lock on the app's files while the query runs: the database
//!   and its `-wal` are copied together ([`SNAPSHOT`]) and the copy is kept only once the main file
//!   and the WAL's header were the same before and after (a checkpoint or a WAL restart in between
//!   starts it over); the `-shm` is never copied, SQLite rebuilds it from the WAL.
//! - **Blobs** come back as `{"base64": …}` (as `params` take them): `sqlite3`'s `-json` prints a blob as
//!   a string, indistinguishable from text and lossy, so the output is `-quote -header`'s SQL literals
//!   ([`parse_sets`]).
//! - **Core Data** (iOS, #2518): `db_query {core_data: true}` puts the store's entities in reach of the SQL by
//!   their own names, and `db_tables` names the entity of each table and the attribute of each column.
//!   Both come from the model the store keeps in itself ([`sim_core::core_data`]).
//! - **Limits**: `limit` rows (default [`DEFAULT_LIMIT`], at most [`MAX_LIMIT`]); `sqlite3`'s
//!   output goes through `head`, so a large table stops the shell once the limit is passed rather
//!   than printing all of it, and the result says `truncated`.
//! - **Safety**: `sqlite3` runs with `-safe` (no `ATTACH`, no `.shell`, no file functions) and
//!   `-bail`; SQL that starts with `.` (a dot-command) is refused. Parameters are bound with
//!   `.parameter set`, never pasted into the SQL.
//! - **Writes** (`db_exec`) go through SQLite's own locking while the app runs, and say so: the app
//!   reads the new rows on its next query, but what it cached (Room's observers, Core Data's
//!   fetched objects) doesn't see a write from another process. On Android `stop_app: true` runs
//!   `am force-stop` first, and the result says which (`app`).
//! - **Changes** (the live view): every read answers a `token` ([`sim_core::db_stamp`]: the
//!   database's and its WAL's size, inode and modification time, the WAL's header and the WAL index's
//!   header), read on the device
//!   before `sqlite3` opens the file. `db_query {if_changed: <token>}` reads only those first
//!   ([`stamp_script`]: a few `stat`s, no `sqlite3`) and answers `{unchanged: true, token}` when the
//!   token is the same, so a poller (the MCP server's `db` resource subscriptions) costs one shell
//!   run per poll until the app commits. No state is kept between calls.
//! - `-safe` needs SQLite 3.37: macOS's has both; on Android the system
//!   image's has them from API 34. An older one is named in the error.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::core_data;
use sim_core::db_stamp::{self, DbStamp};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{need_str, opt_bool, opt_u64, str_param};

#[cfg(test)]
mod tests;

/// The methods this module answers.
pub(crate) const METHODS: &[&str] = &["db_list", "db_tables", "db_query", "db_exec"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Rows a query returns unless it asks for another number.
pub const DEFAULT_LIMIT: usize = 500;
/// The most rows one query returns.
pub const MAX_LIMIT: usize = 10_000;
/// The most bytes of output one `sqlite3` run may print before it is stopped.
const OUTPUT_CAP: usize = 16 << 20;
/// How many bytes of a read's output are kept (`head -c`): `-quote` prints a text's newlines as
/// they are, so lines aren't rows, and the rows are counted by the parser. Under [`OUTPUT_CAP`].
const READ_BYTES: usize = 8 << 20;
/// How long one `sqlite3` run may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a statement waits for another connection's lock (`.timeout`, ms).
const BUSY_MS: u32 = 5000;
/// How many times a snapshot copies the files before giving up on a database that keeps changing.
const SNAPSHOT_TRIES: u32 = 5;
/// What the script prints to stderr after `sqlite3`: its exit status (the pipeline's is `head`'s).
const EXIT_MARK: &str = "simee-exit:";
/// What the script's own refusals start with.
const SIMEE: &str = "simee: ";
/// A file's first bytes when it is a SQLite database.
const MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// One database `db_list` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbFile {
    /// As the file methods name it: relative to the device's data directory (iOS) or `/` (Android).
    pub path: String,
    /// `data` (the app's own container) or an app group's id.
    pub container: String,
    pub bytes: u64,
    /// Its `-wal`'s size, when it has one (a database in WAL mode that a connection has open).
    pub wal_bytes: Option<u64>,
}

impl DbFile {
    fn to_json(&self) -> Value {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        json!({"path": self.path, "name": name, "container": self.container, "bytes": self.bytes, "wal_bytes": self.wal_bytes})
    }
}

/// A database path checked against one app's containers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// The container, as the file methods name paths (`data/user/0/<package>`).
    pub container: String,
    /// The database inside it: plain names joined by `/`, no `.` or `..`.
    pub rel: String,
}

/// What one `sqlite3` run printed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    /// The script's exit status; `None` when it was stopped.
    pub code: Option<i32>,
    /// The output reached [`OUTPUT_CAP`] and was cut there.
    pub truncated: bool,
}

/// What was done to the app for a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppState {
    /// Left as it was: `running` says whether it ran (`None`: not known).
    Untouched { running: Option<bool> },
    /// Stopped before the write (`am force-stop`).
    Stopped,
}

/// Where `sqlite3` runs: the host against an iOS device's containers, or the guest as the app.
pub(crate) trait Target {
    fn platform(&self) -> Platform;
    /// `app`'s databases.
    fn list(&mut self, app: &str) -> Result<Vec<DbFile>, String>;
    /// `path` (as the file methods name it) checked to be in one of `app`'s containers.
    fn locate(&mut self, app: &str, path: &str) -> Result<Located, String>;
    /// Runs `script` (POSIX sh) in `at`'s container with the app's access, and `tmp` as a
    /// directory name the script may make for a snapshot (relative to the container, or absolute).
    fn run(&mut self, app: &str, at: &Located, script: &str) -> Result<Ran, String>;
    /// Where a snapshot's copy may go.
    fn snapshot_dir(&mut self) -> Result<String, String>;
    /// Before a write: stops the app when `stop` (where the platform can), and says what it did.
    fn before_write(&mut self, app: &str, stop: bool) -> Result<AppState, String>;
}

/// Answers one of [`METHODS`] for the device `p` names.
pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let (platform, udid) = crate::methods::resolve(s, p)?;
    match platform {
        Platform::Ios => {
            crate::methods::ios_device_exists(s, platform, str_param(p, "device").unwrap_or("booted"))?;
            // `set` (#409) reaches `info` too: a device of another set has its data there.
            let mut ask = json!({"device": udid});
            if let Some(set) = p.get("set") {
                ask["set"] = set.clone();
            }
            let info = crate::ios::call(&mut s.ios, "info", &ask)?;
            let data = info["data_path"].as_str().ok_or("the simulator service didn't say where this device's data is")?;
            ios_root(p)?;
            // `db_exec` says whether the app was running when it wrote (#4202); no other call asks.
            let running = if method == "db_exec" {
                let mut ask = ask;
                ask["bundle_id"] = p["bundle_id"].clone();
                crate::ios::call(&mut s.ios, "app_state", &ask).ok().and_then(|state| state["running"].as_bool())
            } else {
                None
            };
            answer(&mut IosHost::new(PathBuf::from(data)).with_running(running), method, p)
        }
        Platform::Android => {
            let (root, p) = android_params(method, p)?;
            let android = s.android.backend();
            let d = android.device(&udid)?;
            let adb = d.adb(android)?;
            answer(&mut AndroidGuest { adb, root, tmp: None }, method, &p).map_err(|e| crate::params::bundle_id_hint(e, &p))
        }
    }
}

/// What an iOS call is refused for by its parameters alone, before the device is asked
/// (`refuse_early::IOS`): `root`, then [`request`].
pub(crate) fn ios_early(method: &str, p: &Value) -> Result<(), String> {
    ios_root(p)?;
    request(Platform::Ios, method, p).map(drop)
}

/// `root` is Android's.
fn ios_root(p: &Value) -> Result<(), String> {
    if opt_bool(p, "root")?.unwrap_or(false) {
        return Err("`root` is Android's: an iOS simulator's files are the host user's".into());
    }
    Ok(())
}

/// What an Android call is refused for by its parameters alone ([`crate::android::EARLY`]).
pub(crate) fn android_early(method: &str, p: &Value) -> Result<(), String> {
    let (_, p) = android_params(method, p)?;
    request(Platform::Android, method, &p).map(drop)
}

/// An Android call's `root`, and its parameters as the call reads them (the app named by either
/// of its names).
fn android_params(method: &str, p: &Value) -> Result<(bool, Value), String> {
    let mut p = crate::params::package_alias(p)?.into_owned();
    let root = root_param(method, &p)?;
    if root {
        // A copy made as root and read from there: sqlite3 never opens the app's own files, so it
        // leaves no root-owned `-shm` or journal beside them for the app to trip over.
        p["snapshot"] = true.into();
    }
    Ok((root, p))
}

/// Where a root read keeps its copy, before the random tag.
const ROOT_TMP: &str = "/data/local/tmp/.simee-db-";

/// `root` (#2563): read as root (adbd's own, else `su 0`; never `adb root`) for an app that isn't
/// debuggable. Reads only: a write as root would leave files the app can't own again.
fn root_param(method: &str, p: &Value) -> Result<bool, String> {
    let root = opt_bool(p, "root")?.unwrap_or(false);
    if root && !matches!(method, "db_query" | "db_tables") {
        return Err(format!("`root` reads a copy of the database: `{method}` doesn't take it"));
    }
    Ok(root)
}

/// What a `db_*` call reads from its parameters.
pub(crate) struct Request<'a> {
    app: &'a str,
    /// The database: every method but `db_list` names one.
    path: &'a str,
    sql: &'a str,
    params: Vec<(String, String)>,
    limit: usize,
    if_changed: Option<&'a str>,
    snapshot: bool,
    stop: bool,
    core_data: bool,
}

/// `method`'s parameters on `platform`, read before anything runs: the app, then what each method
/// takes, in the order the call refuses them. [`ios_early`] and [`android_early`] read it before
/// a parked device is unparked.
pub(crate) fn request<'a>(platform: Platform, method: &str, p: &'a Value) -> Result<Request<'a>, String> {
    let app = need_str(p, "bundle_id")?;
    let mut req = Request {
        app,
        path: "",
        sql: "",
        params: Vec::new(),
        limit: DEFAULT_LIMIT,
        if_changed: None,
        snapshot: false,
        stop: false,
        core_data: false,
    };
    match method {
        "db_list" => {}
        "db_tables" => {
            req.path = need_str(p, "path")?;
            req.snapshot = opt_bool(p, "snapshot")?.unwrap_or(false);
        }
        "db_query" => {
            req.sql = checked_sql(need_str(p, "sql")?)?;
            req.params = bound(p.get("params"))?;
            req.limit = limit(p)?;
            req.if_changed = if_changed(p)?;
            req.core_data = opt_bool(p, "core_data")?.unwrap_or(false);
            if req.core_data && platform == Platform::Android {
                return Err("`core_data` is iOS's: Android has no Core Data stores".into());
            }
            req.path = need_str(p, "path")?;
            req.snapshot = opt_bool(p, "snapshot")?.unwrap_or(false);
        }
        "db_exec" => {
            req.sql = checked_sql(need_str(p, "sql")?)?;
            req.params = bound(p.get("params"))?;
            req.limit = limit(p)?;
            if opt_bool(p, "snapshot")?.unwrap_or(false) {
                return Err("`snapshot` is for reads: db_exec writes the live database".into());
            }
            req.stop = opt_bool(p, "stop_app")?.unwrap_or(false);
            if req.stop && platform == Platform::Ios {
                return Err("`stop_app` is Android's: on iOS, `terminate` the app first".into());
            }
            req.path = need_str(p, "path")?;
        }
        other => return Err(format!("unknown method `{other}`")),
    }
    Ok(req)
}

/// Answers `method` on `target`. Every parameter is read before anything runs.
pub(crate) fn answer(target: &mut dyn Target, method: &str, p: &Value) -> Result<Value, String> {
    let Request { app, path, sql, params, limit, if_changed, snapshot, stop, core_data } = request(target.platform(), method, p)?;
    match method {
        "db_list" => {
            let files = target.list(app)?;
            Ok(Value::Array(
                files
                    .iter()
                    .map(|file| {
                        let mut row = file.to_json();
                        let probe = probe(target, app, &file.path);
                        row["readable"] = probe.readable.into();
                        row["empty"] = probe.empty.into();
                        row
                    })
                    .collect(),
            ))
        }
        "db_tables" => {
            let at = target.locate(app, path)?;
            let snapshot = snapshot_dir(target, snapshot)?;
            let plan = Plan { sql: vec![TABLES_SQL.into()], params: Vec::new(), write: false, head: None, snapshot };
            let (sets, _, _) = run_plan(target, app, &at, &plan)?;
            let mut tables = tables(sets.into_iter().next().unwrap_or_default());
            // A store whose model can't be read still has its tables.
            if let Ok(Some(store)) = core_data_store(target, app, &at, &plan, &tables) {
                name_entities(&mut tables, &store);
            }
            Ok(Value::Array(tables))
        }
        "db_query" => {
            let at = target.locate(app, path)?;
            let snapshot = snapshot_dir(target, snapshot)?;
            if let Some(seen) = if_changed
                && let Some(stamp) = read_stamp(target, app, &at)?
                && stamp.same_as(seen)
            {
                return Ok(json!({"unchanged": true, "token": stamp.token()}));
            }
            let (sql, left_out) = if core_data { entity_sql(target, app, &at, &snapshot, sql)? } else { (sql.to_owned(), None) };
            let plan = Plan { sql: vec![sql], params, write: false, head: Some(READ_BYTES), snapshot };
            let (sets, stamp, cut) = run_plan(target, app, &at, &plan)?;
            let mut out = query_result(sets, limit);
            if let Some(why) = left_out {
                out["note"] = json!(out["note"].as_str().map_or_else(|| why.clone(), |note| format!("{note}; {why}")));
            }
            // The stream was cut at the byte bound: rows past it were never read.
            out["truncated"] = json!(out["truncated"] == json!(true) || cut);
            out["token"] = stamp.map(|s| s.token()).into();
            Ok(out)
        }
        _ => {
            let at = target.locate(app, path)?;
            let state = target.before_write(app, stop)?;
            let plan =
                Plan { sql: vec![BEFORE_SQL.into(), sql.into(), CHANGES_SQL.into()], params, write: true, head: None, snapshot: None };
            let (sets, _, _) = run_plan(target, app, &at, &plan)?;
            Ok(exec_result(target.platform(), sets, limit, state))
        }
    }
}

/// The entities of the Core Data store at `at`, whose `tables` were just read as `plan` reads; `None`
/// when it isn't one.
fn core_data_store(
    target: &mut dyn Target,
    app: &str,
    at: &Located,
    plan: &Plan,
    tables: &[Value],
) -> Result<Option<core_data::Store>, String> {
    let has = |name: &str| tables.iter().any(|t| t["name"] == name);
    if target.platform() != Platform::Ios || !has(core_data::MODEL_TABLE) || !has(core_data::ENTITY_TABLE) {
        return Ok(None);
    }
    let sql = vec![
        format!("SELECT Z_ENT AS id, Z_NAME AS name FROM {}", core_data::ENTITY_TABLE),
        format!("SELECT Z_CONTENT AS model FROM {} LIMIT 1", core_data::MODEL_TABLE),
    ];
    let (sets, _, _) = run_plan(target, app, at, &Plan { sql, ..plan.clone() })?;
    let [entities, model] = sets.as_slice() else { return Err("the store's model didn't read".into()) };
    let ids: Vec<(i64, String)> =
        entities.rows.iter().filter_map(|row| Some((row.first()?.as_i64()?, row.get(1)?.as_str()?.to_owned()))).collect();
    let content = model.rows.first().and_then(|row| row.first()).and_then(|v| v["base64"].as_str()).ok_or("the store holds no model")?;
    let content =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, content).map_err(|e| format!("the store's model: {e}"))?;
    let tables: Vec<(String, Vec<String>)> = tables
        .iter()
        .filter_map(|t| {
            let columns = t["columns"].as_array()?.iter().filter_map(|c| c["name"].as_str().map(str::to_owned)).collect();
            Some((t["name"].as_str()?.to_owned(), columns))
        })
        .collect();
    Ok(Some(core_data::Store::new(&core_data::Model::read(&content)?, &ids, &tables)))
}

/// `sql` over the entities it names (`db_query {core_data: true}`), and which of their attributes it
/// can't have.
fn entity_sql(
    target: &mut dyn Target,
    app: &str,
    at: &Located,
    snapshot: &Option<String>,
    sql: &str,
) -> Result<(String, Option<String>), String> {
    let plan = Plan { sql: vec![TABLES_SQL.into()], params: Vec::new(), write: false, head: None, snapshot: snapshot.clone() };
    let (sets, _, _) = run_plan(target, app, at, &plan)?;
    let tables = tables(sets.into_iter().next().unwrap_or_default());
    let store = core_data_store(target, app, at, &plan, &tables)?
        .ok_or("`core_data`: this database isn't a Core Data store that keeps its model (it has no Z_MODELCACHE table)")?;
    let (sql, named) = store.sql(sql);
    let left_out: Vec<String> = named.iter().flat_map(|e| e.ambiguous.iter().map(|a| format!("{}.{a}", e.name))).collect();
    let note = (!left_out.is_empty()).then(|| {
        format!(
            "not readable by name: {} (another entity of the same table has an attribute of that name, and the store doesn't say \
             whose column is whose; query the numbered columns themselves)",
            left_out.join(", ")
        )
    });
    Ok((sql, note))
}

/// Adds to [`tables`]' entries what a Core Data store calls them: a table's `entities`, a column's
/// `attribute` with its `attribute_type`, or the entity a `relationship` leads to.
fn name_entities(tables: &mut [Value], store: &core_data::Store) {
    for table in tables {
        let of: Vec<&core_data::Entity> = store.entities.iter().filter(|e| table["name"] == e.table.as_str()).collect();
        if of.is_empty() {
            continue;
        }
        table["entities"] = of.iter().map(|e| e.name.as_str()).collect();
        for column in table["columns"].as_array_mut().into_iter().flatten() {
            let Some(known) = of.iter().flat_map(|e| &e.columns).find(|c| column["name"] == c.column.as_str()) else { continue };
            column["attribute"] = json!(known.name);
            match &known.kind {
                core_data::Kind::ToOne(entity) => column["relationship"] = json!(entity),
                kind => column["attribute_type"] = json!(kind.type_name()),
            }
        }
    }
}

/// What opening one database read-only showed (`db_list`'s `readable` and `empty`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The file opens read-only and `sqlite_master` reads; `None` when that couldn't be tried
    /// (no `sqlite3` on the device, the run failed).
    pub readable: Option<bool>,
    /// No table has a row; `None` unless `readable`.
    pub empty: Option<bool>,
}

/// The probe script's one line of stdout, after [`PROBE_MARK`].
const PROBE_MARK: &str = "simee-probe:";

/// What [`probe_script`] prints for a database that can't be read, has no rows, or has some.
const PROBE_ANSWERS: [(&str, Probe); 3] = [
    ("unreadable", Probe { readable: Some(false), empty: None }),
    ("empty", Probe { readable: Some(true), empty: Some(true) }),
    ("rows", Probe { readable: Some(true), empty: Some(false) }),
];

/// The script `db_list` runs per database: [`guard`], then two read-only `sqlite3` runs, one to
/// build a `UNION ALL` of `SELECT 1 FROM <table>` over the tables (views and `sqlite_` tables
/// aren't user tables) and one to ask it for a single row. No locks are held past the runs.
pub fn probe_script(rel: &str) -> String {
    let mut s = guard(rel);
    s.push_str(&format!("command -v sqlite3 >/dev/null 2>&1 || {{ echo '{SIMEE}no sqlite3 on this system' >&2; exit 127; }}\n"));
    s.push_str(&format!(
        "q=$(sqlite3 -readonly -cmd '.timeout {BUSY_MS}' \"$f\" \"SELECT group_concat('SELECT 1 FROM ' || char(34) || replace(name, char(34), char(34) || char(34)) || char(34), ' UNION ALL ') FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'\" 2>/dev/null) || {{ echo {PROBE_MARK}unreadable; exit 0; }}\n\
         [ -n \"$q\" ] || {{ echo {PROBE_MARK}empty; exit 0; }}\n\
         r=$(sqlite3 -readonly -cmd '.timeout {BUSY_MS}' \"$f\" \"SELECT 1 FROM ($q) LIMIT 1\" 2>/dev/null) || {{ echo {PROBE_MARK}unreadable; exit 0; }}\n\
         if [ -n \"$r\" ]; then echo {PROBE_MARK}rows; else echo {PROBE_MARK}empty; fi\n"
    ));
    s
}

/// What a [`probe_script`] run printed.
pub fn parse_probe(ran: &Ran) -> Probe {
    if ran.code != Some(0) {
        return Probe::default();
    }
    let word = ran.stdout.lines().find_map(|l| l.trim().strip_prefix(PROBE_MARK));
    PROBE_ANSWERS.iter().find(|(w, _)| Some(*w) == word).map(|(_, p)| *p).unwrap_or_default()
}

/// `path` probed on `target`; a database that can't be located or run reads as unknown.
fn probe(target: &mut dyn Target, app: &str, path: &str) -> Probe {
    let Ok(at) = target.locate(app, path) else { return Probe::default() };
    match target.run(app, &at, &probe_script(&at.rel)) {
        Ok(ran) => parse_probe(&ran),
        Err(_) => Probe::default(),
    }
}

/// `if_changed`: a token an earlier `db_query` answered.
fn if_changed(p: &Value) -> Result<Option<&str>, String> {
    match p.get("if_changed") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) if !t.is_empty() => Ok(Some(t)),
        Some(_) => Err("`if_changed` must be a `token` an earlier db_query answered".into()),
    }
}

/// `snapshot: true`'s directory for the copy, or `None` for a live read.
fn snapshot_dir(target: &mut dyn Target, snapshot: bool) -> Result<Option<String>, String> {
    if snapshot { target.snapshot_dir().map(Some) } else { Ok(None) }
}

fn limit(p: &Value) -> Result<usize, String> {
    match p.get("limit") {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(_) => match opt_u64(p, "limit") {
            Some(n) if (1..=MAX_LIMIT as u64).contains(&n) => Ok(n as usize),
            _ => Err(format!("`limit` must be a whole number from 1 to {MAX_LIMIT}")),
        },
    }
}

/// `sql` unless it is empty or a dot-command (which `sqlite3` would run as one).
fn checked_sql(sql: &str) -> Result<&str, String> {
    let trimmed = sql.trim_start();
    if trimmed.is_empty() {
        return Err("`sql` is empty".into());
    }
    if trimmed.starts_with('.') {
        return Err("`sql` is SQL: sqlite3's dot-commands (`.tables`, `.schema`) aren't run; db_tables lists the tables".into());
    }
    if sql.contains('\0') {
        return Err("`sql` holds a NUL character".into());
    }
    Ok(trimmed)
}

/// Every table and view (not SQLite's own) with its columns, one row per column, in order.
pub const TABLES_SQL: &str = "SELECT m.type AS type, m.name AS name, m.sql AS sql, p.name AS column_name, p.type AS column_type, \
     p.\"notnull\" AS not_null, p.dflt_value AS default_value, p.pk AS pk FROM sqlite_master AS m \
     LEFT JOIN pragma_table_info(m.name) AS p WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
     ORDER BY m.name, p.cid";

/// The row a write starts with: the connection's changes so far (`.parameter set` makes some, in
/// its temp table).
pub const BEFORE_SQL: &str = "SELECT total_changes() AS simee_before";
/// The row a write ends with: the changes after it. The difference is what its statements changed
/// (`last_insert_rowid()` isn't reported: binding a parameter inserts a row too; use `RETURNING`).
pub const CHANGES_SQL: &str = "SELECT total_changes() AS simee_after";

/// The parameters a call binds, as `.parameter set` takes them: each name (`?1`, `:name`, `@name`,
/// `$name`) with its value as a SQL literal. `params` is an object; a key without a prefix is
/// `?<n>` when it is a number and `:<key>` otherwise.
pub fn bound(params: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let map = match params {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map,
        Some(_) => return Err("`params` must be an object: {\"1\": value} for ?1, {\"name\": value} for :name".into()),
    };
    map.iter()
        .map(|(key, value)| {
            let name = match key.chars().next() {
                Some('?' | ':' | '@' | '$') => key.clone(),
                _ if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) => format!("?{key}"),
                _ => format!(":{key}"),
            };
            let body = &name[1..];
            let plain = !body.is_empty() && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            let numbered = name.starts_with('?') && body.bytes().all(|b| b.is_ascii_digit()) && body.parse::<u32>().is_ok_and(|n| n >= 1);
            if !plain || (name.starts_with('?') && !numbered) {
                return Err(format!("`params` key `{key}` isn't a parameter name: use a number (?1) or letters, digits and `_`"));
            }
            Ok((name, literal(value).map_err(|e| format!("`params.{key}`: {e}"))?))
        })
        .collect()
}

/// `value` as a SQL literal: null, an integer, a real, text, or `{"base64": …}` for a blob.
pub fn literal(value: &Value) -> Result<String, String> {
    match value {
        Value::Null => Ok("NULL".into()),
        Value::Bool(b) => Ok(if *b { "1" } else { "0" }.into()),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), ..) => Ok(i.to_string()),
            (None, Some(_), _) => Err("is past a 64-bit integer".into()),
            (None, None, Some(f)) if f.is_finite() => {
                // Debug keeps a decimal point or exponent, so SQLite reads a real.
                Ok(format!("{f:?}"))
            }
            _ => Err("isn't a finite number".into()),
        },
        Value::String(s) if s.contains('\0') => Err("holds a NUL character: pass it as {\"base64\": …}".into()),
        Value::String(s) => Ok(format!("'{}'", s.replace('\'', "''"))),
        Value::Object(o) if o.len() == 1 && o.get("base64").is_some_and(Value::is_string) => {
            use base64::Engine as _;
            let b64 = o["base64"].as_str().unwrap_or_default();
            let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("base64: {e}"))?;
            Ok(format!("X'{}'", bytes.iter().map(|b| format!("{b:02X}")).collect::<String>()))
        }
        _ => Err("must be null, a boolean, a number, a string or {\"base64\": …}".into()),
    }
}

/// A `.parameter set` line for `sqlite3 -cmd`: the literal in a double-quoted argument, whose
/// backslash escapes `sqlite3` resolves (so a newline in text stays one argument).
pub fn parameter_command(name: &str, literal: &str) -> String {
    let mut arg = String::with_capacity(literal.len() + 2);
    for c in literal.chars() {
        match c {
            '\\' => arg.push_str("\\\\"),
            '"' => arg.push_str("\\\""),
            '\n' => arg.push_str("\\n"),
            '\r' => arg.push_str("\\r"),
            '\t' => arg.push_str("\\t"),
            c => arg.push(c),
        }
    }
    format!(".parameter set {name} \"{arg}\"")
}

/// One `sqlite3` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The SQL, one argument each (each its own result set).
    pub sql: Vec<String>,
    /// [`bound`]'s parameters.
    pub params: Vec<(String, String)>,
    /// Open the database for writing; otherwise `-readonly` (live) and `PRAGMA query_only`.
    pub write: bool,
    /// Keep this many bytes of output (`head -c`), stopping `sqlite3` past them; the rows are counted by the parser.
    pub head: Option<usize>,
    /// Read a consistent copy made in this directory ([`SNAPSHOT`]) instead of the live files.
    pub snapshot: Option<String>,
}

/// `sqlite3`'s arguments for `plan` on the database `file`.
pub fn sqlite_args(plan: &Plan, file: &str) -> Vec<String> {
    let mut args: Vec<String> = ["-safe", "-bail", "-quote", "-header"].map(String::from).to_vec();
    if !plan.write && plan.snapshot.is_none() {
        args.push("-readonly".into());
    }
    args.extend(["-cmd".into(), format!(".timeout {BUSY_MS}")]);
    for (name, literal) in &plan.params {
        args.extend(["-cmd".into(), parameter_command(name, literal)]);
    }
    args.push(file.into());
    // A read's first statement, after the parameters (`.parameter set` writes them to a temp
    // table). Not a `-cmd`: from SQLite 3.54 `-bail` with an SQL `-cmd` runs none of the SQL
    // arguments and exits 0 (macOS 26's sqlite3), so every read would answer nothing. It prints no
    // rows, so the result sets are the plan's.
    if !plan.write {
        args.push("PRAGMA query_only=1".into());
    }
    for sql in &plan.sql {
        args.extend([sql.clone(), SET_END_SQL.into()]);
    }
    args
}

/// The script's snapshot step, with `$f` the database and `$t` the copy's directory: copies the
/// database, then its WAL, until the main file (size and modification time) and the WAL's
/// header (where a restart changes the salts) are the same after the copy as before, then points
/// `$f` at the copy. A WAL appended to meanwhile is fine: SQLite stops at the last frame whose
/// checksum holds. GNU and toybox `stat -c`, BSD `stat -f`.
pub const SNAPSHOT: &str = r#"st() { [ -e "$1" ] || { echo none; return; }; stat -c '%s %y' "$1" 2>/dev/null || stat -f '%z %Fm' "$1"; }
fp() { st "$f"; [ -e "$f-wal" ] && head -c 32 "$f-wal" | cksum; }
rm -rf "$t" && mkdir -p "$t" || exit 1
trap 'rm -rf "$t"' EXIT
i=0
while :; do
  b=$(fp)
  cp "$f" "$t/db" || exit 1
  rm -f "$t/db-wal"
  if [ -e "$f-wal" ]; then cp "$f-wal" "$t/db-wal" || exit 1; fi
  [ "$(fp)" = "$b" ] && break
  i=$((i+1))
  [ "$i" -ge TRIES ] && { echo 'simee: the database kept changing while it was copied; try again, or read it live' >&2; exit 4; }
done
f="$t/db"
"#;

/// The script's change readings, with `$f` the database: its and its `-wal`'s size, inode and
/// modification time, the WAL header's `cksum` and the `cksum` of the `-shm`'s first 48 bytes
/// (the WAL-index header, whose change counter and last frame move on every commit; the read marks
/// readers write start at byte 96 and stay out), as [`db_stamp::STAMP_PREFIX`] lines on stderr
/// ([`DbStamp::parse`] reads them). GNU and toybox `stat -c`, BSD `stat -f`.
pub const STAMP: &str = r#"st() { [ -e "$1" ] || { echo none; return; }; stat -c '%s %i %y' "$1" 2>/dev/null || stat -f '%z %i %Fm' "$1"; }
echo "simee-stamp:db $(st "$f")" >&2
echo "simee-stamp:wal $(st "$f-wal")" >&2
if [ -e "$f-wal" ]; then echo "simee-stamp:walhdr $(head -c 32 "$f-wal" | cksum)" >&2; fi
if [ -e "$f-shm" ]; then echo "simee-stamp:shmhdr $(head -c 48 "$f-shm" | cksum)" >&2; fi
"#;

/// The start of every script: `$f` is `rel`, checked to be a regular file in the container (and
/// with `realpath`, that no symlink takes it out).
fn guard(rel: &str) -> String {
    use sim_android::apps::shell_quote as q;
    let mut s = format!("f={}\n", q(&format!("./{rel}")));
    s.push_str(&format!("[ -f \"$f\" ] || {{ echo '{SIMEE}no such database: {}' >&2; exit 2; }}\n", rel.replace('\'', "")));
    s.push_str(&format!(
        "if command -v realpath >/dev/null 2>&1; then c=$(realpath .) && r=$(realpath \"$f\") || exit 1; \
         case \"$r\" in \"$c\"/*) ;; *) echo '{SIMEE}path escapes the container' >&2; exit 3;; esac; fi\n"
    ));
    s
}

/// The script `if_changed` runs first: [`guard`] and [`STAMP`], no `sqlite3`.
pub fn stamp_script(rel: &str) -> String {
    format!("{}{STAMP}", guard(rel))
}

/// The script `plan` runs in the database's container: [`guard`], a read's [`STAMP`] (before the
/// snapshot's copy or `sqlite3` opens the file, so a commit while it reads moves the next token),
/// a snapshot when asked, then `sqlite3`, printing its exit status to stderr after [`EXIT_MARK`].
pub fn script(plan: &Plan, rel: &str) -> String {
    use sim_android::apps::shell_quote as q;
    let mut s = guard(rel);
    if !plan.write {
        s.push_str(STAMP);
    }
    s.push_str(&format!("command -v sqlite3 >/dev/null 2>&1 || {{ echo '{SIMEE}no sqlite3 on this system' >&2; exit 127; }}\n"));
    if let Some(dir) = &plan.snapshot {
        s.push_str(&format!("t={}\n", q(dir)));
        s.push_str(&SNAPSHOT.replace("TRIES", &SNAPSHOT_TRIES.to_string()));
    }
    let args: Vec<String> = sqlite_args(plan, "\u{0}").into_iter().map(|a| if a == "\u{0}" { "\"$f\"".into() } else { q(&a) }).collect();
    let run = format!("{{ sqlite3 {}; echo \"{EXIT_MARK}$?\" >&2; }}", args.join(" "));
    match plan.head {
        Some(n) => s.push_str(&format!("{run} | head -c {n}\n")),
        None => s.push_str(&format!("{run}\n")),
    }
    s
}

/// What a run printed, with its change readings taken out of stderr: the stamp (`None` when they
/// weren't all there) and the rest.
fn take_stamp(mut ran: Ran) -> (Ran, Option<DbStamp>) {
    let stamp = DbStamp::parse(&ran.stderr);
    ran.stderr = db_stamp::strip(&ran.stderr);
    (ran, stamp)
}

/// Runs `plan` and reads its result sets, and for a read the database's stamp before it.
fn run_plan(target: &mut dyn Target, app: &str, at: &Located, plan: &Plan) -> Result<(Vec<Set>, Option<DbStamp>, bool), String> {
    let (ran, stamp) = take_stamp(target.run(app, at, &script(plan, &at.rel))?);
    outcome(&ran, plan.head)?;
    Ok((parse_sets(&ran.stdout)?, stamp, cut_by_head(&ran, plan.head)))
}

/// The database's stamp alone ([`stamp_script`]); `None` when it can't be read whole.
fn read_stamp(target: &mut dyn Target, app: &str, at: &Located) -> Result<Option<DbStamp>, String> {
    let (ran, stamp) = take_stamp(target.run(app, at, &stamp_script(&at.rel))?);
    outcome(&ran, None)?;
    Ok(stamp)
}

/// Whether `head` (a byte bound) kept all it was allowed: the output may go on past it.
fn cut_by_head(ran: &Ran, head: Option<usize>) -> bool {
    head.is_some_and(|n| ran.stdout.len() >= n)
}

/// Fails with what went wrong when the run did; `head` is how many bytes it kept.
pub fn outcome(ran: &Ran, head: Option<usize>) -> Result<(), String> {
    let (status, stderr) = take_exit(&ran.stderr);
    if let Some(line) = stderr.lines().find_map(|l| l.trim().strip_prefix(SIMEE)) {
        return Err(line.to_owned());
    }
    if ran.truncated {
        return Err(format!("sqlite3 printed more than {} MiB; ask for fewer rows or columns", OUTPUT_CAP >> 20));
    }
    let cut_by_head = cut_by_head(ran, head);
    match status {
        Some(0) => Ok(()),
        // SIGPIPE: `head` had what it keeps and closed the pipe.
        Some(141) if cut_by_head => Ok(()),
        _ if stderr.contains("unknown option") && (stderr.contains("quote") || stderr.contains("safe")) => Err(format!(
            "this system's sqlite3 is too old: it needs -safe (SQLite 3.37; Android API 34 or later). It said: {}",
            last_line(&stderr)
        )),
        Some(_) if !stderr.trim().is_empty() => Err(sqlite_error(&stderr)),
        Some(code) => Err(format!("sqlite3 exited with status {code}")),
        // The mark never came: the script stopped before sqlite3 ran, or was stopped.
        None if ran.code == Some(0) => Ok(()),
        None if !stderr.trim().is_empty() => Err(sqlite_error(&stderr)),
        None => Err(format!("the database script failed (status {:?})", ran.code)),
    }
}

/// `sqlite3`'s error, without its `Error: ` and `in prepare, ` prefixes.
fn sqlite_error(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let text = lines.join("; ");
    let text = text.strip_prefix("Error: ").unwrap_or(&text);
    let text = text.strip_prefix("Parse error: ").unwrap_or(text);
    let text = text.strip_prefix("in prepare, ").or_else(|| text.strip_prefix("stepping, ")).unwrap_or(text);
    format!("sqlite3: {text}")
}

fn last_line(text: &str) -> &str {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// The status after [`EXIT_MARK`] (its last one) and stderr without its marks.
fn take_exit(stderr: &str) -> (Option<i32>, String) {
    let mut status = None;
    let mut rest = String::new();
    for line in stderr.lines() {
        match line.trim().strip_prefix(EXIT_MARK) {
            Some(code) => status = code.trim().parse().ok(),
            None => {
                rest.push_str(line);
                rest.push('\n');
            }
        }
    }
    (status, rest)
}

/// One statement's rows: its columns in order (the first row's) and each row's values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Set {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

/// The statement that ends each result set in `sqlite3`'s output ([`sqlite_args`] runs it after
/// every statement): `-quote` prints nothing between sets, and a set's header is a row of quoted
/// texts like any other row, so only this one's header, [`SET_END_COLUMN`], says where a set ends.
pub const SET_END_SQL: &str = "SELECT 1 AS simee_set_end";
const SET_END_COLUMN: &str = "simee_set_end";

/// `sqlite3 -quote -header`'s output as result sets (#4202). `-json` can't tell a blob from text
/// (it prints both as a string), so values are read as the SQL literals `-quote` prints: `'text'`
/// (a quote doubled, newlines as they are), `X'hex'` for a blob (answered as
/// [`sim_core::blob::to_json`]), a number, `NULL` and `Inf`/`-Inf`. A statement's set is its header
/// row (the column names, quoted) then its rows, and ends at [`SET_END_SQL`]'s; a statement with no
/// rows prints nothing. A set cut short by `head` ends at its last whole row; a row cut mid-way (by
/// the output cap) ends the reading.
pub fn parse_sets(stdout: &str) -> Result<Vec<Set>, String> {
    let mut sets: Vec<Set> = Vec::new();
    let mut current: Option<Set> = None;
    let mut skip = false;
    let mut rest = stdout;
    while let Some((values, after)) = read_row(rest).map_err(|e| format!("can't read sqlite3's row `{}`: {e}", short(rest)))? {
        rest = after;
        if std::mem::take(&mut skip) {
            continue;
        }
        if values == [json!(SET_END_COLUMN)] && is_marker_row(rest) {
            // The marker's own row follows its header.
            skip = true;
            sets.extend(current.take());
            continue;
        }
        match current.as_mut() {
            Some(set) => set.rows.push(values),
            None => {
                let columns = values.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
                let Some(columns) = columns else { return Err(format!("sqlite3 printed `{}`, not a result header", short(rest))) };
                current = Some(Set { columns, rows: Vec::new() });
            }
        }
    }
    sets.extend(current);
    Ok(sets)
}

/// Whether `rest` (what follows a row) starts with the marker's own row (`1`), or the stream ends: a data row that only reads like the
/// marker's header, `'simee_set_end'`, isn't followed by it unless the table holds that pair too.
fn is_marker_row(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with("1\n")
}

/// The first line of `-quote` output as values, and the text after it; `None` when `text` has no
/// whole line left (the end, or a row the output cap cut).
fn read_row(text: &str) -> Result<Option<(Vec<Value>, &str)>, String> {
    let bytes = text.as_bytes();
    let mut values = Vec::new();
    let mut at = 0;
    loop {
        let Some(&first) = bytes.get(at) else { return Ok(None) };
        let unistr = text[at..].starts_with(UNISTR);
        let (value, end) = if first == b'\'' || unistr || (matches!(first, b'X' | b'x') && bytes.get(at + 1) == Some(&b'\'')) {
            // SQLite prints a blob as `X'…'`; some builds (CI's macOS runner) print `x'…'` (#4288).
            let blob = matches!(first, b'X' | b'x');
            let start = at
                + if blob {
                    2
                } else if unistr {
                    UNISTR.len()
                } else {
                    1
                };
            let mut end = start;
            let mut quoted = String::new();
            loop {
                let Some(close) = text[end..].find('\'') else { return Ok(None) };
                quoted.push_str(&text[end..end + close]);
                end += close + 1;
                if !blob && bytes.get(end) == Some(&b'\'') {
                    quoted.push('\'');
                    end += 1;
                } else {
                    break;
                }
            }
            if unistr {
                // `unistr('…')` closes with its parenthesis.
                match bytes.get(end) {
                    Some(b')') => end += 1,
                    None => return Ok(None),
                    Some(_) => return Err(format!("expected `)` after `{}`", short(&quoted))),
                }
                (Value::String(unescape_unistr(&quoted)?), end)
            } else if blob {
                let raw = sim_core::blob::from_hex(&quoted).ok_or_else(|| format!("`X'{}'` isn't hex", short(&quoted)))?;
                (sim_core::blob::to_json(&raw), end)
            } else {
                (Value::String(quoted), end)
            }
        } else {
            let len = text[at..].find([',', '\n']).unwrap_or(text.len() - at);
            let word = &text[at..at + len];
            if at + len == text.len() {
                return Ok(None);
            }
            (plain_value(word)?, at + len)
        };
        values.push(value);
        match bytes.get(end) {
            Some(b',') => at = end + 1,
            Some(b'\n') => return Ok(Some((values, &text[end + 1..]))),
            Some(_) => return Err(format!("expected `,` after `{}`", short(&text[at..end]))),
            None => return Ok(None),
        }
    }
}

/// What SQLite 3.50+'s `-quote` prints a text holding a control character as: `unistr('a\u0001b')`.
const UNISTR: &str = "unistr('";

/// `unistr`'s argument as text: `\\`, `\XXXX`, `\uXXXX`, `\+XXXXXX` and `\UXXXXXXXX` (hex) stand for a
/// backslash or a code point; any other character is itself.
fn unescape_unistr(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits = match chars.clone().next() {
            Some('\\') => {
                chars.next();
                out.push('\\');
                continue;
            }
            Some('u') => {
                chars.next();
                4
            }
            Some('U') => {
                chars.next();
                8
            }
            Some('+') => {
                chars.next();
                6
            }
            _ => 4,
        };
        let hex: String = chars.by_ref().take(digits).collect();
        let code = u32::from_str_radix(&hex, 16).ok().filter(|_| hex.len() == digits).and_then(char::from_u32);
        out.push(code.ok_or_else(|| format!("`\\{hex}` in `unistr('{}')` isn't a character", short(text)))?);
    }
    Ok(out)
}

/// An unquoted value: `NULL`, a number, or SQLite's infinities (which JSON can't hold: strings).
fn plain_value(word: &str) -> Result<Value, String> {
    match word {
        "NULL" => Ok(Value::Null),
        "Inf" => Ok(json!("Infinity")),
        "-Inf" => Ok(json!("-Infinity")),
        _ => {
            if let Ok(i) = word.parse::<i64>() {
                return Ok(json!(i));
            }
            word.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| format!("`{}` isn't a value", short(word)))
        }
    }
}

fn short(s: &str) -> String {
    if s.len() <= 120 { s.to_owned() } else { format!("{}…", &s[..s.floor_char_boundary(120)]) }
}

/// `db_query`'s answer: the first statement's columns and rows, at most `limit`.
pub fn query_result(sets: Vec<Set>, limit: usize) -> Value {
    let more = sets.len().saturating_sub(1);
    let total: usize = sets.iter().map(|s| s.rows.len()).sum();
    let mut first = sets.into_iter().next().unwrap_or_default();
    let truncated = total > limit;
    first.rows.truncate(limit);
    let mut out = json!({"columns": first.columns, "rows": first.rows, "row_count": first.rows.len(), "truncated": truncated});
    if more > 0 {
        out["other_sets"] = json!(more);
        out["note"] = json!("the SQL ran as several statements; this is the first one's result");
    }
    out
}

/// `db_exec`'s answer: the rows its statements changed (between [`BEFORE_SQL`] and
/// [`CHANGES_SQL`]), the rows they returned (`RETURNING`), at most `limit`, and what was done to
/// the app.
pub fn exec_result(platform: Platform, mut sets: Vec<Set>, limit: usize, state: AppState) -> Value {
    let count = |set: Option<Set>| set.and_then(|s| s.rows.first()?.first()?.as_i64());
    let after = count(sets.pop());
    let before = if sets.is_empty() { None } else { count(Some(sets.remove(0))) };
    let changes = after.zip(before).map(|(a, b)| a - b);
    let returned = sets.into_iter().find(|s| !s.rows.is_empty()).unwrap_or_default();
    let truncated = returned.rows.len() > limit;
    let rows: Vec<Vec<Value>> = returned.rows.into_iter().take(limit).collect();
    let (app, running) = match state {
        AppState::Untouched { running } => ("untouched", running),
        AppState::Stopped => ("stopped", None),
    };
    let note = match (platform, state) {
        (Platform::Android, AppState::Stopped) => {
            "the app was stopped (am force-stop) before the write: it reads the new rows when it starts"
        }
        (Platform::Android, _) => {
            "written through SQLite's own locking, beside the running app: it reads the new rows on its next query, but Room's \
             observers (Flow, LiveData) don't fire for a write from another process; stop_app: true stops the app first"
        }
        (Platform::Ios, _) => {
            "written through SQLite's own locking, which the app's process shares: it reads the new rows on its next fetch, but \
             Core Data keeps objects it already fetched until it refreshes them"
        }
    };
    json!({"changes": changes, "columns": returned.columns, "rows": rows, "truncated": truncated, "app": app, "running": running, "through": "sqlite_locking",
        "note": note})
}

/// [`TABLES_SQL`]'s rows as one entry a table or view: `{name, type, sql, columns}`.
pub fn tables(set: Set) -> Vec<Value> {
    let col = |name: &str| set.columns.iter().position(|c| c == name);
    let at = |row: &[Value], i: Option<usize>| i.and_then(|i| row.get(i).cloned()).unwrap_or(Value::Null);
    let (ty, name, sql) = (col("type"), col("name"), col("sql"));
    let (cname, ctype, notnull, default, pk) = (col("column_name"), col("column_type"), col("not_null"), col("default_value"), col("pk"));
    let mut out: Vec<Value> = Vec::new();
    for row in &set.rows {
        let table = at(row, name);
        if out.last().is_none_or(|t| t["name"] != table) {
            out.push(json!({"name": table, "type": at(row, ty), "sql": at(row, sql), "columns": []}));
        }
        let column = at(row, cname);
        if column.is_null() {
            continue;
        }
        let entry = json!({"name": column, "type": at(row, ctype), "not_null": at(row, notnull).as_i64().is_some_and(|n| n != 0),
            "default": at(row, default), "pk": at(row, pk).as_i64().unwrap_or(0)});
        if let Some(Value::Array(columns)) = out.last_mut().map(|t| &mut t["columns"]) {
            columns.push(entry);
        }
    }
    out
}

/// `rel` as plain names joined by `/`: no empty, `.` or `..` part, nothing absolute.
pub fn plain_rel(rel: &str) -> Result<String, String> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|p| *p == "." || *p == "..") || rel.contains('\0') {
        return Err(format!("`{rel}` isn't a database path in the container"));
    }
    Ok(parts.join("/"))
}

/// An Android `path` in `app`'s data directory: `data/user/0/<app>/…` or `data/data/<app>/…`.
pub fn android_locate(app: &str, path: &str) -> Result<Located, String> {
    let trimmed = path.trim_start_matches('/');
    let outside =
        || format!("`{path}` isn't in {app}'s data directory: give a path as db_list lists it (data/user/0/{app}/databases/<name>)");
    let rest = trimmed
        .strip_prefix(&format!("data/user/0/{app}/"))
        .or_else(|| trimmed.strip_prefix(&format!("data/data/{app}/")))
        .ok_or_else(|| {
            if trimmed.starts_with("data/user/") && !trimmed.starts_with("data/user/0/") {
                format!("`{path}` is another user's: the database methods reach user 0's apps (run-as)")
            } else {
                outside()
            }
        })?;
    Ok(Located { container: format!("data/user/0/{app}"), rel: plain_rel(rest).map_err(|_| outside())? })
}

/// The lines `db_list`'s Android script prints, `<bytes>|<wal bytes or ->|./<path>`, as databases
/// in `container`.
pub fn parse_android_list(out: &str, container: &str) -> Vec<DbFile> {
    let mut files: Vec<DbFile> = out
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '|');
            let bytes = fields.next()?.trim().parse().ok()?;
            let wal = fields.next()?.trim();
            let rel = fields.next()?.strip_prefix("./")?;
            let rel = plain_rel(rel).ok()?;
            Some(DbFile { path: format!("{container}/{rel}"), container: "data".into(), bytes, wal_bytes: wal.parse().ok() })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// `db_list` on Android: every regular file in the data directory (symlinks not followed) whose
/// first bytes are SQLite's, with its size and its WAL's.
/// Sizes come from toybox's `stat -c` on the device, GNU's on a Linux host and BSD's `stat -f` on
/// a Mac, where the tests run it.
pub const ANDROID_LIST: &str = r#"sz() { stat -c %s "$1" 2>/dev/null || stat -f %z "$1"; }
find . -type f ! -name '*-wal' ! -name '*-shm' ! -name '*-journal' 2>/dev/null | while IFS= read -r f; do
  [ "$(head -c 15 "$f" 2>/dev/null)" = "SQLite format 3" ] || continue
  w=-; [ -f "$f-wal" ] && w=$(sz "$f-wal")
  echo "$(sz "$f")|$w|$f"
done; true"#;

/// The Android backend: `sqlite3` in the guest as the app (`run-as`), over adb.
struct AndroidGuest {
    adb: sim_android::apps::Adb,
    /// Run as root, not as the app: for an app `run-as` refuses (#2563).
    root: bool,
    /// The root read's copy of the database, removed again after every run that could have made it.
    tmp: Option<String>,
}

impl AndroidGuest {
    /// Removes the root read's copy (`/data/local/tmp/.simee-db-<tag>`), best effort: a missing one
    /// is the normal case.
    fn remove_root_copy(&self) {
        let Some(dir) = self.tmp.as_deref().filter(|d| d.starts_with(ROOT_TMP)) else { return };
        let limits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(15), max_bytes: 4 << 10 };
        let _ = self.adb.exec_root("rm", &["-rf".into(), dir.to_owned()], &[], limits);
    }

    /// Runs `script` in the guest as `app`, in its data directory.
    fn as_app(&self, app: &str, script: &str) -> Result<Ran, String> {
        use sim_android::apps::shell_quote as q;
        sim_android::apps::package_name(app)?;
        let inner = format!("cd /data/user/0/{app} || exit 1\n{script}");
        let limits = sim_android::procs::ExecLimits { timeout: RUN_TIMEOUT, max_bytes: OUTPUT_CAP };
        if self.root {
            let ran = self.adb.exec_root("sh", &["-c".into(), inner], &[], limits).map_err(|e| format!("as root: {e}"));
            // The script removes its copy as it ends; a run that timed out or failed was killed
            // before that, so the copy goes here, whatever the run did.
            self.remove_root_copy();
            let ran = ran?;
            return Ok(Ran { stdout: ran.stdout, stderr: ran.stderr, code: ran.exit_code, truncated: ran.truncated });
        }
        let line = format!("run-as {app} sh -c {}", q(&inner));
        let ran = self.adb.exec("sh", &["-c".into(), line], &[], limits)?;
        run_as_refusal(app, &ran.stderr)?;
        Ok(Ran { stdout: ran.stdout, stderr: ran.stderr, code: ran.exit_code, truncated: ran.truncated })
    }
}

/// `run-as`'s refusal as the reason the app's databases can't be reached.
pub fn run_as_refusal(app: &str, stderr: &str) -> Result<(), String> {
    let line = stderr.lines().map(str::trim).find(|l| l.starts_with("run-as:"));
    match line {
        None => Ok(()),
        Some(l) if l.contains("unknown package") => Err(format!("{app} isn't installed (`apps` lists what is)")),
        Some(l) if l.contains("not debuggable") => Err(format!(
            "{app} isn't debuggable: the database methods reach an app's files through run-as, which needs a debuggable build ({l})"
        )),
        Some(l) => Err(format!("can't run as {app}: {l}")),
    }
}

impl Target for AndroidGuest {
    fn platform(&self) -> Platform {
        Platform::Android
    }

    fn list(&mut self, app: &str) -> Result<Vec<DbFile>, String> {
        let ran = self.as_app(app, ANDROID_LIST)?;
        if ran.code != Some(0) {
            return Err(format!("listing {app}'s databases failed: {}", last_line(&ran.stderr)));
        }
        Ok(parse_android_list(&ran.stdout, &format!("data/user/0/{app}")))
    }

    fn locate(&mut self, app: &str, path: &str) -> Result<Located, String> {
        android_locate(app, path)
    }

    fn run(&mut self, app: &str, _at: &Located, script: &str) -> Result<Ran, String> {
        self.as_app(app, script)
    }

    fn snapshot_dir(&mut self) -> Result<String, String> {
        let tag = sim_core::entropy::hex(8).map_err(|e| e.to_string())?;
        // As root the copy goes where no app owns it, and the script removes it when it ends.
        if self.root {
            let dir = format!("{ROOT_TMP}{tag}");
            self.tmp = Some(dir.clone());
            return Ok(dir);
        }
        Ok(format!("cache/.simee-db-{tag}"))
    }

    fn before_write(&mut self, app: &str, stop: bool) -> Result<AppState, String> {
        sim_android::apps::package_name(app)?;
        let limits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(15), max_bytes: 64 << 10 };
        let pids = self.adb.exec("pidof", &[app.to_owned()], &[], limits)?;
        let running = Some(!pids.stdout.trim().is_empty());
        if !stop {
            return Ok(AppState::Untouched { running });
        }
        let stopped = self.adb.exec("am", &["force-stop".into(), app.to_owned()], &[], limits)?;
        match stopped.exit_code {
            Some(0) => Ok(AppState::Stopped),
            _ => Err(format!("am force-stop {app} failed: {}", last_line(&format!("{}{}", stopped.stdout, stopped.stderr)))),
        }
    }
}

/// A container's metadata file on iOS.
pub(crate) const METADATA: &str = ".com.apple.mobile_container_manager.metadata.plist";

/// The identifier a container's metadata names, read in process (no `plutil`).
pub(crate) fn container_id(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join(METADATA)).ok()?;
    crate::prefs::plist::decode(&bytes).ok()?.get("MCMMetadataIdentifier")?.as_str().map(str::to_owned)
}

/// The directory under `base` whose container metadata names `id`.
pub(crate) fn find_container(base: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(base).ok()?.flatten().map(|e| e.path()).find(|dir| container_id(dir).as_deref() == Some(id))
}

/// The app groups the app in `bundle` (its bundle container) is entitled to.
pub(crate) fn groups_of(bundle: &Path) -> Vec<String> {
    let Some(app) =
        std::fs::read_dir(bundle).ok().and_then(|it| it.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "app")))
    else {
        return Vec::new();
    };
    let named = std::fs::read(app.join("Info.plist"))
        .ok()
        .and_then(|b| crate::prefs::plist::decode(&b).ok()?.get("CFBundleExecutable")?.as_str().map(str::to_owned));
    let Some(name) = named.or_else(|| Some(app.file_stem()?.to_string_lossy().into_owned())) else { return Vec::new() };
    std::fs::read(app.join(name)).map(|b| crate::prefs::ios::entitled_groups(&b)).unwrap_or_default()
}

/// The iOS backend: the host's `sqlite3` against the device's data directory.
pub(crate) struct IosHost {
    data: PathBuf,
    /// Whether the app was running, when the caller asked (`db_exec`).
    running: Option<bool>,
    /// The snapshot directories made, removed when this is dropped (the script removes them too).
    made: Vec<PathBuf>,
}

impl Drop for IosHost {
    fn drop(&mut self) {
        for dir in &self.made {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl IosHost {
    pub(crate) fn new(data: PathBuf) -> IosHost {
        IosHost { data, running: None, made: Vec::new() }
    }

    pub(crate) fn with_running(mut self, running: Option<bool>) -> IosHost {
        self.running = running;
        self
    }

    /// `app`'s containers: its data container (`data`) and each group's it is entitled to, as
    /// (name, path relative to the data directory).
    fn containers(&self, app: &str) -> Result<Vec<(String, String)>, String> {
        let rel = |p: &Path| slash_rel(p, &self.data);
        let dir = find_container(&self.data.join("Containers/Data/Application"), app)
            .ok_or_else(|| format!("`{app}` has no data container on this device: is it installed?"))?;
        let mut out = vec![("data".to_owned(), rel(&dir).ok_or("container outside the data directory")?)];
        if let Some(bundle) = find_container(&self.data.join("Containers/Bundle/Application"), app) {
            for group in groups_of(&bundle) {
                if let Some(dir) = find_container(&self.data.join("Containers/Shared/AppGroup"), &group).as_deref().and_then(rel) {
                    out.push((group, dir));
                }
            }
        }
        Ok(out)
    }
}

/// `path` relative to `data`, named as the API names every path it reports and takes: `/` between
/// its parts on every host (Windows' own separator is `\`). `None` outside `data`.
pub fn slash_rel(path: &Path, data: &Path) -> Option<String> {
    let rel = path.strip_prefix(data).ok()?;
    Some(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
}

/// The databases under `root` (relative to `data`), `container` naming it, symlinks not followed,
/// at most `depth` directories down.
pub fn scan(data: &Path, root: &str, container: &str, depth: usize) -> Vec<DbFile> {
    let mut found = Vec::new();
    let mut stack = vec![(data.join(root), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, level)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 100_000 {
                return found;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() && level < depth {
                stack.push((path, level + 1));
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !kind.is_file() || name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal") {
                continue;
            }
            let mut head = [0u8; 16];
            let is_db = std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == MAGIC;
            if !is_db {
                continue;
            }
            let Some(rel) = slash_rel(&path, data) else { continue };
            let wal = PathBuf::from(format!("{}-wal", path.display()));
            found.push(DbFile {
                path: rel,
                container: container.to_owned(),
                bytes: entry.metadata().map(|m| m.len()).unwrap_or(0),
                wal_bytes: std::fs::symlink_metadata(&wal).ok().filter(|m| m.is_file()).map(|m| m.len()),
            });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

impl Target for IosHost {
    fn platform(&self) -> Platform {
        Platform::Ios
    }

    fn list(&mut self, app: &str) -> Result<Vec<DbFile>, String> {
        let mut all = Vec::new();
        for (name, dir) in self.containers(app)? {
            all.extend(scan(&self.data, &dir, &name, 16));
        }
        Ok(all)
    }

    fn locate(&mut self, app: &str, path: &str) -> Result<Located, String> {
        // The API's paths are `/`-separated; Windows takes its own `\` too.
        let path = if cfg!(windows) { path.replace('\\', "/") } else { path.to_owned() };
        let given = plain_rel(path.trim_start_matches('/'))?;
        let containers = self.containers(app)?;
        let (container, rest) = containers
            .iter()
            .find_map(|(_, dir)| Some((dir.clone(), given.strip_prefix(&format!("{dir}/"))?.to_owned())))
            .ok_or_else(|| format!("`{path}` isn't in one of {app}'s containers: give a path as db_list lists it"))?;
        let rel = plain_rel(&rest)?;
        // A symlink in the container mustn't take the path out of it.
        let root = self.data.join(&container).canonicalize().map_err(|e| format!("{container}: {e}"))?;
        let real = self.data.join(&container).join(&rel).canonicalize().map_err(|_| format!("no such database: {rel}"))?;
        if !real.starts_with(&root) || real.components().any(|c| c == Component::ParentDir) {
            return Err("path escapes the container".into());
        }
        Ok(Located { container, rel })
    }

    fn run(&mut self, _app: &str, at: &Located, script: &str) -> Result<Ran, String> {
        run_host(&self.data.join(&at.container), script, RUN_TIMEOUT, OUTPUT_CAP)
    }

    fn snapshot_dir(&mut self) -> Result<String, String> {
        let dir = std::env::temp_dir().join(format!("simee-db-{}", sim_core::entropy::hex(8).map_err(|e| e.to_string())?));
        self.made.push(dir.clone());
        Ok(dir.to_string_lossy().into_owned())
    }

    fn before_write(&mut self, _app: &str, _stop: bool) -> Result<AppState, String> {
        Ok(AppState::Untouched { running: self.running })
    }
}

/// Runs `script` with the host's `sh` in `dir`: its output (each stream at most `cap` bytes; past
/// that, or past `timeout`, its process group is stopped).
pub fn run_host(dir: &Path, script: &str, timeout: Duration, cap: usize) -> Result<Ran, String> {
    let mut command = Command::new("sh");
    command.args(["-c", script]).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, group) = crate::procgroup::spawn(&mut command).map_err(|e| format!("can't run sh: {e}"))?;
    let read = |stream: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let full = stream.is_some_and(|s| s.take(cap as u64 + 1).read_to_end(&mut out).is_ok() && out.len() > cap);
            out.truncate(cap);
            (out, full)
        })
    };
    let out = read(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let pace = sim_core::child_wait::Pace::new(Duration::from_millis(10));
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            group.kill();
            let _ = child.wait();
            break None;
        }
        pace.rest();
    };
    let (stdout, out_full) = out.join().map_err(|_| "reading sqlite3's output failed")?;
    let (stderr, err_full) = err.join().map_err(|_| "reading sqlite3's errors failed")?;
    if timed_out {
        return Err(format!("sqlite3 ran past {}s; stopped it", timeout.as_secs()));
    }
    Ok(Ran {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code: status.and_then(|s| s.code()),
        truncated: out_full || err_full,
    })
}
