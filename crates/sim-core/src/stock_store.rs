//! The stock-tool paths of iOS `containers`, `certs` and `cert_remove` (#2743): the host's `plutil`
//! reads a container's metadata identifier, and the `sqlite3` CLI reads and edits trustd's
//! `TrustStore.sqlite3`. The native paths read the same data in process (a bplist reader and
//! rusqlite). This is the pure half: the command lines, the SQL and the parsing of what the tools
//! print, so each is tested on every host; `sim-api` runs them.

/// The `tsettings` key `hex(sha256)` compares with: only hex digits, so it can't carry SQL.
fn checked_hex(hex: &str) -> Result<&str, String> {
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("`{hex}` is not hex"));
    }
    Ok(hex)
}

/// `plutil`'s arguments printing the container metadata plist's `key` (a string) on its own.
pub fn plutil_extract_args(key: &str, file: &str) -> Vec<String> {
    ["-extract", key, "raw", "-o", "-", file].map(str::to_owned).to_vec()
}

/// The identifier `plutil -extract ... raw` printed; `None` when it printed nothing.
pub fn parse_plutil_raw(stdout: &str) -> Option<String> {
    Some(stdout.trim()).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// `sqlite3`'s arguments running `sql` against `db`, waiting out trustd's lock for 5 s (the
/// native path's busy timeout). `-init /dev/null -batch -noheader -list` keep a user's
/// `~/.sqliterc` from changing the output's mode, headers or separators.
pub fn sqlite_args(db: &str, sql: &str) -> Vec<String> {
    ["-init", "/dev/null", "-batch", "-noheader", "-list", "-cmd", ".timeout 5000", db, sql].map(str::to_owned).to_vec()
}

/// The statement counting the rows holding the root whose SHA-256 is `hex`.
pub fn count_sql(hex: &str) -> Result<String, String> {
    Ok(format!("SELECT count(*) FROM tsettings WHERE hex(sha256) = '{}';", checked_hex(hex)?))
}

/// The statement deleting the rows holding the root whose SHA-256 is `hex`.
pub fn delete_sql(hex: &str) -> Result<String, String> {
    Ok(format!("DELETE FROM tsettings WHERE hex(sha256) = '{}';", checked_hex(hex)?))
}

/// The statement listing each row's certificate as hex, one per line, in table order; a row with
/// no data is left out (as the native read leaves it).
pub const ROOTS_SQL: &str = "SELECT hex(data) FROM tsettings WHERE data IS NOT NULL AND length(data) > 0;";

/// The number `sqlite3` printed for a count.
pub fn parse_count(stdout: &str) -> Result<i64, String> {
    stdout.trim().parse().map_err(|_| format!("sqlite3 printed `{}`, not a count", stdout.trim()))
}

/// The certificates (DER) from [`ROOTS_SQL`]'s lines.
pub fn parse_roots(stdout: &str) -> Result<Vec<Vec<u8>>, String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| crate::paste::hex_decode(l).ok_or_else(|| format!("sqlite3 printed `{l}`, not hex")))
        .collect()
}

/// Where two backends' answers differ (one line each, by JSON pointer), for the tests and the
/// parity harness that run both on the same data: empty means they agree. A thin name for
/// [`crate::backend::parity_diff`] with nothing left out.
pub fn disagreements(native: &serde_json::Value, stock: &serde_json::Value) -> Vec<String> {
    crate::backend::parity_diff(native, stock, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_command_lines_name_the_key_the_file_and_the_wait() {
        assert_eq!(
            plutil_extract_args("MCMMetadataIdentifier", "/c/m.plist").join(" "),
            "-extract MCMMetadataIdentifier raw -o - /c/m.plist"
        );
        assert_eq!(
            sqlite_args("/t.db", "SELECT 1;"),
            vec!["-init", "/dev/null", "-batch", "-noheader", "-list", "-cmd", ".timeout 5000", "/t.db", "SELECT 1;"],
            "no ~/.sqliterc, no headers, list mode"
        );
    }

    #[test]
    fn a_sha_that_is_not_hex_never_reaches_the_sql() {
        assert_eq!(count_sql("AB01").as_deref(), Ok("SELECT count(*) FROM tsettings WHERE hex(sha256) = 'AB01';"));
        assert_eq!(delete_sql("cd02").as_deref(), Ok("DELETE FROM tsettings WHERE hex(sha256) = 'cd02';"));
        for bad in ["", "AB'; DROP TABLE tsettings; --", "xyz"] {
            assert!(count_sql(bad).is_err() && delete_sql(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_tools_output_is_parsed() {
        assert_eq!(parse_plutil_raw("com.example.app\n").as_deref(), Some("com.example.app"));
        assert_eq!(parse_plutil_raw("\n"), None);
        assert_eq!((parse_count("2\n"), parse_count("")), (Ok(2), Err("sqlite3 printed ``, not a count".to_owned())));
        assert_eq!(parse_roots("3082AA\n\n3082bb\n"), Ok(vec![vec![0x30, 0x82, 0xAA], vec![0x30, 0x82, 0xBB]]));
        assert_eq!(parse_roots(""), Ok(vec![]));
        assert!(parse_roots("3082A\n").is_err() && parse_roots("zz\n").is_err());
    }

    #[test]
    fn disagreements_are_listed_by_pointer() {
        let a = json!([{"bundle_id": "x", "data_bytes": 1}]);
        assert!(disagreements(&a, &a).is_empty());
        let diff = disagreements(&a, &json!([{"bundle_id": "y", "data_bytes": 1}]));
        assert_eq!(diff.len(), 1, "{diff:?}");
        assert!(diff[0].contains("bundle_id"), "{diff:?}");
    }
}
