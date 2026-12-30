//! A clone that runs against its own data (#3278): CoreSimulator's clone copies a booted-once
//! template's data directory verbatim, template UDID and all, so the clone's Safari and system
//! apps would resolve to the template's directory. [`clone`] makes the copy and then rewrites
//! the template's UDID to the clone's (`sim_core::clone_relocate`), checkpointing each SQLite
//! write-ahead log in process first and checking each rewritten database afterwards; a clone
//! that can't be relocated is deleted.

use std::path::Path;
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sim_core::clone_relocate::{self, Databases, Relocation};
use sim_coresim::{Context, Device};

use crate::params::err;
use crate::settle::round;

/// Clones `template` (shut down) as `name` and relocates the copy: the new device and
/// `{files, links, checkpointed, verified, relocate_s}` (with `checkpoint_failed` when a log
/// couldn't be folded in, `reindexed` when a database's indexes had to be rebuilt). The error
/// names the file, the step and the OS error.
pub(crate) fn clone(ctx: &Context, template: &Device, name: &str) -> Result<(Device, Value), String> {
    let made = ctx.clone_device(template, name).map_err(err)?;
    isolate(ctx, template, made, name)
}

/// `made`, a copy of `template` named `name`, once the template's UDID in its data is its own.
pub(crate) fn isolate(ctx: &Context, template: &Device, made: Device, name: &str) -> Result<(Device, Value), String> {
    let from = template.info().udid;
    clone_relocate::relocate_or_discard(made, |d| relocate(&from, d), |d| ctx.delete(&d).map_err(|e| format!("{e}")))
        .map_err(|e| format!("relocating {name} from {}: {e}", template.info().name))
}

/// Rewrites `template`'s UDID in `d`'s data to `d`'s own: what changed.
pub(crate) fn relocate(template: &str, d: &Device) -> Result<Value, String> {
    let t = Instant::now();
    let r = Relocation::new(template, &d.info().udid)?;
    let report = clone_relocate::relocate(Path::new(&d.data_path()), &r, &mut Sqlite)?;
    let mut out = json!({
        "files": report.files,
        "links": report.links,
        "checkpointed": report.checkpointed,
        "verified": report.verified,
        "relocate_s": round(t.elapsed().as_secs_f64()),
    });
    if !report.checkpoint_failed.is_empty() {
        out["checkpoint_failed"] = json!(report.checkpoint_failed);
    }
    if !report.reindexed.is_empty() {
        out["reindexed"] = json!(report.reindexed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
    }
    Ok(out)
}

/// Relocation's SQLite work, in process (bundled SQLite).
struct Sqlite;

impl Databases for Sqlite {
    fn checkpoint(&mut self, db: &Path) -> Result<(), String> {
        checkpoint(db)
    }

    fn verify(&mut self, db: &Path) -> Result<bool, String> {
        verify(db)
    }
}

fn open(db: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| format!("opening: {e}"))
}

/// Folds `db`'s write-ahead log into it and truncates the log. The clone is shut down, so a lock
/// is a failure to report, not one to wait out.
fn checkpoint(db: &Path) -> Result<(), String> {
    let why = |e: rusqlite::Error| format!("{e}");
    let conn = open(db)?;
    // (busy, log frames, checkpointed frames): busy is 1 when a reader or writer kept it from
    // finishing.
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).map_err(why)?;
    if busy != 0 {
        return Err("the checkpoint was blocked".into());
    }
    Ok(())
}

/// Checks a rewritten database's structure: a rewritten key can change its place in an index's
/// (or a WITHOUT ROWID table's) order, because the template's UDID and the clone's sort
/// differently against other IDs, and SQLite reads that as corruption. `PRAGMA integrity_check`
/// (which checks key order and looks every row up in every index); on failure `REINDEX`, which
/// rebuilds every index and WITHOUT ROWID table in key order, and the check again. `Ok(true)` when
/// it reindexed; an error with what the check (or the rebuild) found when it still fails.
fn verify(db: &Path) -> Result<bool, String> {
    let conn = open(db)?;
    if problems(&conn)?.is_empty() {
        return Ok(false);
    }
    conn.execute_batch("REINDEX").map_err(|e| format!("REINDEX: {e}"))?;
    match problems(&conn)?.as_slice() {
        [] => Ok(true),
        still => {
            Err(format!("integrity_check still fails after REINDEX: {}", still.iter().take(3).cloned().collect::<Vec<_>>().join("; ")))
        }
    }
}

/// `PRAGMA integrity_check`'s findings: empty when it says `ok`.
fn problems(conn: &Connection) -> Result<Vec<String>, String> {
    let why = |e: rusqlite::Error| format!("integrity_check: {e}");
    let mut st = conn.prepare("PRAGMA integrity_check").map_err(why)?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(why)?;
    let found: Vec<String> = rows.collect::<Result<_, _>>().map_err(why)?;
    Ok(found.into_iter().filter(|p| p != "ok").collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::scratch::Scratch;

    const T: &str = "1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
    const C: &str = "B578DF4D-9D4C-418A-AC07-3959D3C67EC4";

    /// A database whose only copy of the template's UDID is in an uncheckpointed WAL frame:
    /// relocation folds it in and rewrites the database, and SQLite reads the clone's UDID back.
    #[test]
    fn a_wal_frame_is_folded_in_then_rewritten() {
        let s = Scratch::new("clone-isolation-wal");
        let db = s.join("Library/FrontBoard/applicationState.db");
        std::fs::create_dir_all(db.parent().expect("parent")).expect("mkdir");
        let writer = Connection::open(&db).expect("create");
        writer.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).expect("wal");
        writer.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE t(path TEXT);").expect("schema");
        writer.execute("INSERT INTO t VALUES (?1)", [format!("/Devices/{T}/data/Containers")]).expect("insert");
        // Leave the frame in the log: copy the files the way a clone does, while the writer
        // still holds them open (the WAL isn't folded in on close).
        let copy = Scratch::new("clone-isolation-wal-copy");
        let to = copy.join("Library/FrontBoard");
        std::fs::create_dir_all(&to).expect("mkdir");
        for f in ["applicationState.db", "applicationState.db-wal"] {
            std::fs::copy(db.with_file_name(f), to.join(f)).expect("copy");
        }
        drop(writer);
        let wal = std::fs::read(to.join("applicationState.db-wal")).expect("wal");
        assert!(wal.windows(36).any(|w| w == T.as_bytes()), "the row is only in the log");

        let r = Relocation::new(T, C).expect("udids");
        let report = clone_relocate::relocate(copy.path(), &r, &mut Sqlite).expect("relocate");
        assert_eq!(report.checkpointed, 1);
        assert!(report.checkpoint_failed.is_empty(), "{:?}", report.checkpoint_failed);
        let conn = Connection::open(to.join("applicationState.db")).expect("open");
        let path: String = conn.query_row("SELECT path FROM t", [], |r| r.get(0)).expect("row");
        assert_eq!(path, format!("/Devices/{C}/data/Containers"));
    }

    /// A row whose indexed key holds the template's UDID next to a row with another ID that sorts
    /// between the template's and the clone's: T (`1020…`) sorts before `5555…`, C (`B578…`)
    /// after it, so the rewrite leaves the index out of order.
    const BETWEEN: &str = "55555555-5555-4555-8555-555555555555";

    fn database(dir: &Scratch, schema: &str) -> std::path::PathBuf {
        let db = dir.join("Library/state.db");
        std::fs::create_dir_all(db.parent().expect("parent")).expect("mkdir");
        let conn = Connection::open(&db).expect("create");
        conn.execute_batch(schema).expect("schema");
        for id in [T, BETWEEN] {
            conn.execute("INSERT INTO t(k, v) VALUES (?1, 1)", [format!("/Devices/{id}/data")]).expect("insert");
        }
        db
    }

    #[test]
    fn an_index_whose_order_the_rewrite_flipped_is_rebuilt() {
        let s = Scratch::new("clone-isolation-reindex");
        let db = database(&s, "CREATE TABLE t(k TEXT, v INTEGER); CREATE INDEX t_k ON t(k);");
        let r = Relocation::new(T, C).expect("udids");
        let report = clone_relocate::relocate(s.path(), &r, &mut Sqlite).expect("relocate");
        assert_eq!((report.files, report.verified), (1, 1));
        assert_eq!(report.reindexed, vec![db.clone()], "the rewrite left the index out of order");
        let conn = Connection::open(&db).expect("open");
        let ok: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).expect("check");
        assert_eq!(ok, "ok");
        // The index answers lookups for the rewritten key again.
        let n: i64 = conn
            .query_row("SELECT count(*) FROM t INDEXED BY t_k WHERE k = ?1", [format!("/Devices/{C}/data")], |r| r.get(0))
            .expect("lookup");
        assert_eq!(n, 1);
    }

    #[test]
    fn a_database_whose_order_does_not_change_needs_no_reindex() {
        let s = Scratch::new("clone-isolation-in-order");
        let db = s.join("a.db");
        let conn = Connection::open(&db).expect("create");
        conn.execute_batch("CREATE TABLE t(k TEXT); CREATE INDEX t_k ON t(k);").expect("schema");
        conn.execute("INSERT INTO t VALUES (?1)", [format!("/Devices/{T}/data")]).expect("insert");
        drop(conn);
        let report = clone_relocate::relocate(s.path(), &Relocation::new(T, C).expect("udids"), &mut Sqlite).expect("relocate");
        assert_eq!((report.verified, report.reindexed.len()), (1, 0));
    }

    #[test]
    fn a_without_rowid_table_out_of_order_is_rebuilt() {
        let s = Scratch::new("clone-isolation-without-rowid");
        let db = database(&s, "CREATE TABLE t(k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID;");
        let report = clone_relocate::relocate(s.path(), &Relocation::new(T, C).expect("udids"), &mut Sqlite).expect("relocate");
        assert_eq!(report.reindexed, vec![db.clone()]);
        let conn = Connection::open(&db).expect("open");
        let n: i64 =
            conn.query_row("SELECT count(*) FROM t WHERE k = ?1", [format!("/Devices/{BETWEEN}/data")], |r| r.get(0)).expect("lookup");
        assert_eq!(n, 1, "the row the disorder hid is found by its key again");
    }

    #[test]
    fn a_database_no_rebuild_fixes_fails_the_relocation() {
        // The clone's own UDID already beside the template's in a unique column: the rewrite
        // makes them equal, and no rebuild can make a unique index of two equal keys.
        let s = Scratch::new("clone-isolation-unfixable");
        let db = s.join("a.db");
        let conn = Connection::open(&db).expect("create");
        conn.execute_batch("CREATE TABLE t(k TEXT UNIQUE);").expect("schema");
        for id in [T, C] {
            conn.execute("INSERT INTO t VALUES (?1)", [id]).expect("insert");
        }
        drop(conn);
        let err = clone_relocate::relocate(s.path(), &Relocation::new(T, C).expect("udids"), &mut Sqlite).expect_err("unfixable");
        assert!(err.starts_with(&format!("checking {}: REINDEX: UNIQUE constraint failed", db.display())), "{err}");
    }
}
