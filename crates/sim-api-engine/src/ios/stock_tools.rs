//! `containers`, `certs` and `cert_remove` on iOS with two paths (#2743, #2428):
//!
//! - native: the in-process bplist reader (`db::container_id`) and rusqlite on trustd's store
//!   (`trust_store`), no host tool spawned.
//! - stock: the host's `plutil` per container and the `sqlite3` CLI on the store, the command
//!   lines and parsing in `sim_core::stock_store`.
//!
//! Both read the same files, so both answer the same; the tests run them on one fixture and
//! compare. The checks do no device work: they look for the device and the tool.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use sim_core::platform::Platform;
use sim_core::stock_store as tool;
use sim_coresim::Device;

use super::{Session, trust_store};
use crate::params::err;

const PLUTIL: &str = "/usr/bin/plutil";
const SQLITE3: &str = "/usr/bin/sqlite3";
/// How long one tool run may take: `sqlite3` waits out trustd's lock for 5 s itself.
const LIMIT: Duration = Duration::from_secs(15);

/// Which path reads or edits the trust store.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Via {
    Native,
    Stock,
}

/// The device, once the host tool the stock path runs is there.
fn stock_check(s: &mut Session, p: &Value, program: &str) -> Result<Device, String> {
    let d = s.device(p)?;
    if !Path::new(program).is_file() {
        return Err(format!("{program} isn't on this host"));
    }
    Ok(d)
}

/// `containers` on iOS by the path `backend` asks for.
pub(super) fn containers(s: &mut Session, p: &Value) -> Result<Value, String> {
    let sizes = p.get("sizes").and_then(Value::as_bool).unwrap_or(false);
    let list = |d: &Device, id: &dyn Fn(&Path) -> Option<String>| {
        serde_json::to_value(sim_debug::storage::apps(Path::new(&d.data_path()), sizes, id)).map_err(err)
    };
    crate::backend::run(
        "containers",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| s.device(p), |_: &mut Session, d: Device| list(&d, &crate::containers::container_id)),
        (|s: &mut Session| stock_check(s, p, PLUTIL), |_: &mut Session, d: Device| list(&d, &plutil_id)),
    )
}

/// A container's identifier from `plutil` (one spawn per container).
fn plutil_id(dir: &Path) -> Option<String> {
    let file = dir.join(crate::containers::METADATA);
    if !file.is_file() {
        return None;
    }
    let mut cmd = std::process::Command::new(PLUTIL);
    cmd.args(tool::plutil_extract_args("MCMMetadataIdentifier", &file.display().to_string()));
    let out = crate::memtools::run_command(cmd, "plutil", LIMIT).ok()?;
    if out.code != Some(0) { None } else { tool::parse_plutil_raw(&out.stdout) }
}

/// `certs` on iOS by the path `backend` asks for.
pub(super) fn certs(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "certs",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| s.device(p), |_: &mut Session, d: Device| super::certs_list(&d, Via::Native)),
        (|s: &mut Session| stock_check(s, p, SQLITE3), |_: &mut Session, d: Device| super::certs_list(&d, Via::Stock)),
    )
}

/// `cert_remove` on iOS by the path `backend` asks for.
pub(super) fn cert_remove(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "cert_remove",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| s.device(p), |_: &mut Session, d: Device| super::cert_remove(&d, p, Via::Native)),
        (|s: &mut Session| stock_check(s, p, SQLITE3), |_: &mut Session, d: Device| super::cert_remove(&d, p, Via::Stock)),
    )
}

/// How many rows of the store at `db` hold the root whose SHA-256 is `hex`.
#[cfg(any(test, feature = "testing"))]
pub(super) fn count(via: Via, db: &Path, hex: &str) -> Result<i64, String> {
    match via {
        Via::Native => trust_store::count(db, hex),
        Via::Stock => tool::parse_count(&sqlite(db, &tool::count_sql(hex)?)?),
    }
}

/// Deletes the rows holding the root whose SHA-256 is `hex`; how many went.
pub(super) fn remove(via: Via, db: &Path, hex: &str) -> Result<usize, String> {
    match via {
        Via::Native => trust_store::remove(db, hex),
        Via::Stock => {
            let before = tool::parse_count(&sqlite(db, &tool::count_sql(hex)?)?)?;
            sqlite(db, &tool::delete_sql(hex)?)?;
            let left = tool::parse_count(&sqlite(db, &tool::count_sql(hex)?)?)?;
            if left != 0 {
                return Err(format!("{}: {left} row(s) with SHA-256 {hex} remain", db.display()));
            }
            Ok(usize::try_from(before).unwrap_or(0))
        }
    }
}

/// Every row's certificate (DER), in table order; a row with no data is left out.
pub(super) fn roots(via: Via, db: &Path) -> Result<Vec<Vec<u8>>, String> {
    match via {
        Via::Native => trust_store::roots(db),
        Via::Stock => tool::parse_roots(&sqlite(db, tool::ROOTS_SQL)?),
    }
}

/// Runs `sql` on `db` through the `sqlite3` CLI; what it printed.
fn sqlite(db: &Path, sql: &str) -> Result<String, String> {
    let mut cmd = std::process::Command::new(SQLITE3);
    cmd.args(tool::sqlite_args(&db.display().to_string(), sql));
    let out = crate::memtools::run_command(cmd, "sqlite3", LIMIT)?;
    if out.code != Some(0) {
        return Err(format!("{}: {}", db.display(), out.stderr.trim()));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A scratch directory of its own.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-stocktools-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    /// A trust store with trustd's table and three roots (one with no data), at `dir`.
    fn store(dir: &Path) -> std::path::PathBuf {
        let db = dir.join("TrustStore.sqlite3");
        let conn = rusqlite::Connection::open(&db).expect("create");
        conn.execute_batch(
            "CREATE TABLE tsettings(sha256 BLOB NOT NULL DEFAULT '', subj BLOB NOT NULL DEFAULT '', tset BLOB, data BLOB, \
             PRIMARY KEY(sha256));
             INSERT INTO tsettings VALUES (x'AB01', x'00', NULL, x'3082AA');
             INSERT INTO tsettings VALUES (x'CD02', x'00', NULL, x'3082BB');
             INSERT INTO tsettings VALUES (x'EF03', x'00', NULL, NULL);",
        )
        .expect("schema");
        db
    }

    /// A container directory whose metadata plist names `id`, in binary form as the container manager
    /// writes it (the native reader reads only that).
    fn container(base: &Path, dir: &str, id: &str) {
        let path = base.join(dir);
        std::fs::create_dir_all(&path).expect("container");
        std::fs::write(
            path.join(crate::containers::METADATA),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>MCMMetadataIdentifier</key>\
                 <string>{id}</string></dict></plist>"
            ),
        )
        .expect("plist");
        let status = std::process::Command::new(PLUTIL)
            .args(["-convert", "binary1"])
            .arg(path.join(crate::containers::METADATA))
            .status()
            .expect("plutil");
        assert!(status.success(), "plutil -convert binary1");
    }

    #[test]
    fn both_paths_read_the_same_container_identifiers() {
        let dir = scratch("ids");
        container(&dir, "A1", "com.example.one");
        container(&dir, "B2", "com.example.two");
        std::fs::create_dir_all(dir.join("C3")).expect("no metadata");
        let (native, stock): (Vec<_>, Vec<_>) =
            ["A1", "B2", "C3"].iter().map(|d| (crate::containers::container_id(&dir.join(d)), plutil_id(&dir.join(d)))).unzip();
        assert_eq!(native, vec![Some("com.example.one".to_owned()), Some("com.example.two".to_owned()), None]);
        let (n, s) = (json!(native), json!(stock));
        assert!(tool::disagreements(&n, &s).is_empty(), "{:?}", tool::disagreements(&n, &s));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn both_paths_read_count_and_remove_the_same_roots() {
        let (a, b) = (scratch("store-native"), scratch("store-stock"));
        let (native, stock) = (store(&a), store(&b));
        let read =
            |via, db: &Path| json!({"roots": roots(via, db).expect("roots"), "ab": count(via, db, "AB01"), "none": count(via, db, "0000")});
        let (n, s) = (read(Via::Native, &native), read(Via::Stock, &stock));
        assert_eq!(n["ab"], json!({"Ok": 1}), "{n}");
        assert!(tool::disagreements(&n, &s).is_empty(), "{:?}", tool::disagreements(&n, &s));
        let removed = |via, db: &Path| json!({"first": remove(via, db, "AB01"), "again": remove(via, db, "AB01"), "roots": roots(via, db)});
        let (n, s) = (removed(Via::Native, &native), removed(Via::Stock, &stock));
        assert_eq!(n["first"], json!({"Ok": 1}), "{n}");
        assert!(tool::disagreements(&n, &s).is_empty(), "{:?}", tool::disagreements(&n, &s));
        std::fs::remove_dir_all(a).ok();
        std::fs::remove_dir_all(b).ok();
    }
}
