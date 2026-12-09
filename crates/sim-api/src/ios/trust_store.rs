//! The device's trust store, trustd's `TrustStore.sqlite3` (one `tsettings` row per root a user,
//! a profile or `simctl keychain add-root-cert` added, keyed by its SHA-256), read and written in
//! process through the system's libsqlite3: no `sqlite3` spawn per call (#2743).
//!
//! A booted device's trustd holds the database open and writes to it, so every connection waits
//! out its lock ([`BUSY`]) rather than failing with `database is locked`, as the `sqlite3 -cmd
//! '.timeout 5000'` these calls replace did. Reads open the file read-only; nothing here creates
//! a database that isn't there.

use std::path::Path;
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

/// How long a statement waits for trustd's lock.
const BUSY: Duration = Duration::from_secs(5);

fn open(db: &Path, readonly: bool) -> Result<Connection, String> {
    let mode = if readonly { OpenFlags::SQLITE_OPEN_READ_ONLY } else { OpenFlags::SQLITE_OPEN_READ_WRITE };
    let conn = Connection::open_with_flags(db, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| why(db, &e))?;
    conn.busy_timeout(BUSY).map_err(|e| why(db, &e))?;
    Ok(conn)
}

fn why(db: &Path, e: &rusqlite::Error) -> String {
    format!("{}: {e}", db.display())
}

/// How many rows hold the root whose SHA-256 is `hex` (upper-case hex, as `hex()` prints it).
pub(super) fn count(db: &Path, hex: &str) -> Result<i64, String> {
    open(db, true)?.query_row("SELECT count(*) FROM tsettings WHERE hex(sha256) = ?1", [hex], |r| r.get(0)).map_err(|e| why(db, &e))
}

/// Deletes the rows holding the root whose SHA-256 is `hex`; how many went. An error when one is
/// still there afterwards.
pub(super) fn remove(db: &Path, hex: &str) -> Result<usize, String> {
    let conn = open(db, false)?;
    let removed = conn.execute("DELETE FROM tsettings WHERE hex(sha256) = ?1", [hex]).map_err(|e| why(db, &e))?;
    let left: i64 =
        conn.query_row("SELECT count(*) FROM tsettings WHERE hex(sha256) = ?1", [hex], |r| r.get(0)).map_err(|e| why(db, &e))?;
    if left != 0 {
        return Err(format!("{}: {left} row(s) with SHA-256 {hex} remain", db.display()));
    }
    Ok(removed)
}

/// Every row's certificate (its `data`, DER), in table order; a row with no data is left out.
pub(super) fn roots(db: &Path) -> Result<Vec<Vec<u8>>, String> {
    let conn = open(db, true)?;
    let mut stmt = conn.prepare("SELECT data FROM tsettings").map_err(|e| why(db, &e))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(match r.get_ref(0)? {
                ValueRef::Blob(b) | ValueRef::Text(b) if !b.is_empty() => Some(b.to_vec()),
                _ => None,
            })
        })
        .map_err(|e| why(db, &e))?;
    let mut out = Vec::new();
    for row in rows {
        out.extend(row.map_err(|e| why(db, &e))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store with trustd's table (`tsettings`: sha256, subj, tset, data) and two roots, in a
    /// directory of its own.
    fn store(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("simee-truststore-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let db = dir.join("TrustStore.sqlite3");
        let conn = Connection::open(&db).expect("create");
        conn.execute_batch(
            "CREATE TABLE tsettings(sha256 BLOB NOT NULL DEFAULT '', subj BLOB NOT NULL DEFAULT '', tset BLOB, data BLOB, \
             PRIMARY KEY(sha256));
             INSERT INTO tsettings VALUES (x'AB01', x'00', NULL, x'3082AA');
             INSERT INTO tsettings VALUES (x'CD02', x'00', NULL, x'3082BB');
             INSERT INTO tsettings VALUES (x'EF03', x'00', NULL, NULL);",
        )
        .expect("schema");
        (dir, db)
    }

    #[test]
    fn reads_counts_and_removes_roots_by_sha() {
        let (dir, db) = store("rw");
        assert_eq!(roots(&db).expect("roots"), vec![vec![0x30, 0x82, 0xAA], vec![0x30, 0x82, 0xBB]], "a NULL data row is left out");
        assert_eq!((count(&db, "AB01"), count(&db, "0000")), (Ok(1), Ok(0)));
        assert_eq!(remove(&db, "AB01"), Ok(1));
        assert_eq!((remove(&db, "AB01"), count(&db, "AB01")), (Ok(0), Ok(0)), "a second remove changes nothing");
        assert_eq!(roots(&db).expect("roots"), vec![vec![0x30, 0x82, 0xBB]]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_missing_store_is_an_error_and_is_not_created() {
        let dir = std::env::temp_dir().join(format!("simee-truststore-none-{}", std::process::id()));
        let db = dir.join("TrustStore.sqlite3");
        assert!(count(&db, "AB01").is_err() && remove(&db, "AB01").is_err() && roots(&db).is_err());
        assert!(!db.exists(), "nothing creates the store");
    }

    #[test]
    fn statements_wait_out_another_writers_lock() {
        let (dir, db) = store("busy");
        let holder = Connection::open(&db).expect("holder");
        holder.execute_batch("BEGIN EXCLUSIVE").expect("lock");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            holder.execute_batch("COMMIT").expect("unlock");
        });
        let started = std::time::Instant::now();
        assert_eq!(remove(&db, "CD02"), Ok(1), "waits for the lock rather than failing with `database is locked`");
        assert!(started.elapsed() >= Duration::from_millis(250), "{:?}", started.elapsed());
        release.join().expect("join");
        std::fs::remove_dir_all(dir).ok();
    }
}
