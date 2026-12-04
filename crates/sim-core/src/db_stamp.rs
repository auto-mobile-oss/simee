//! A SQLite database's change token (#185's live view): what `db_query` answers as `token` and
//! takes back as `if_changed`, so a poller re-reads a database only when it changed.
//!
//! A database's committed state lives in two files: the main file and, in WAL mode, its `-wal`.
//! A commit appends frames to the WAL (its size and modification time move); a checkpoint writes
//! them into the main file (its modification time moves, its size may) and may truncate the WAL; a
//! WAL restart rewrites it from the start under a new header (its salts change, its size may not).
//! So the token covers each file's size and modification time, and the WAL's first 32 bytes (its
//! header) as a checksum. A rollback-journal database changes the main file on every commit.
//!
//! The `-shm` is left out on purpose: it is the WAL's index, shared memory that readers write too
//! (their read marks), so `db_query`'s own read would move it and every poll would see a change.
//! Everything in it is derived from the WAL, which the token already covers.
//!
//! SQLite's `PRAGMA data_version` is not used: it counts changes seen by one connection, and every
//! `db_query` is its own `sqlite3` process with its own connection, so the number means nothing
//! from one call to the next.
//!
//! The device prints the readings ([`STAMP_PREFIX`] lines, from `stat` and `cksum`); this module
//! reads them and makes the token. The modification time is kept as the text `stat` printed (GNU
//! and toybox `%y`, BSD `%Fm`): nanoseconds on APFS, ext4 and f2fs, so two commits in one second
//! that leave the WAL's size alone (after a restart) still differ.

use std::fmt::Write as _;

/// What each of the device's reading lines starts with (on stderr, before `sqlite3` runs).
pub const STAMP_PREFIX: &str = "simee-stamp:";
/// What a token starts with: the version of what it covers, so a token from another build is
/// never taken as unchanged.
pub const TOKEN_VERSION: &str = "v1";

/// One file's size and modification time, or that it isn't there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileStamp {
    Missing,
    Present { bytes: u64, mtime: String },
}

impl FileStamp {
    /// `stat`'s `<size> <mtime…>` line, or `none`.
    pub fn parse(text: &str) -> Option<FileStamp> {
        let text = text.trim();
        if text == "none" {
            return Some(FileStamp::Missing);
        }
        let (bytes, mtime) = text.split_once(' ')?;
        let mtime = mtime.trim();
        if mtime.is_empty() {
            return None;
        }
        Some(FileStamp::Present { bytes: bytes.parse().ok()?, mtime: mtime.to_owned() })
    }

    fn describe(&self) -> String {
        match self {
            FileStamp::Missing => "-".into(),
            FileStamp::Present { bytes, mtime } => format!("{bytes}@{mtime}"),
        }
    }
}

/// A database's readings: its main file, its `-wal`, and the WAL header's checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbStamp {
    pub db: FileStamp,
    pub wal: FileStamp,
    /// `cksum` of the WAL's first 32 bytes; `None` without a WAL.
    pub wal_header: Option<String>,
}

impl DbStamp {
    /// The readings among `text`'s lines (`simee-stamp:db …`, `simee-stamp:wal …`,
    /// `simee-stamp:walhdr …`); other lines are skipped. `None` when the main file's or the WAL's
    /// reading is missing or unreadable, or the main file isn't there: no token then, so a
    /// poller always re-reads.
    pub fn parse(text: &str) -> Option<DbStamp> {
        let (mut db, mut wal, mut wal_header) = (None, None, None);
        for line in text.lines() {
            let Some(rest) = line.trim().strip_prefix(STAMP_PREFIX) else { continue };
            let (key, value) = rest.split_once(' ').unwrap_or((rest, ""));
            match key {
                "db" => db = Some(FileStamp::parse(value)?),
                "wal" => wal = Some(FileStamp::parse(value)?),
                "walhdr" => wal_header = Some(value.split_whitespace().collect::<Vec<_>>().join(" ")),
                _ => {}
            }
        }
        let (db, wal) = (db?, wal?);
        if db == FileStamp::Missing {
            return None;
        }
        let wal_header = if wal == FileStamp::Missing { None } else { wal_header };
        Some(DbStamp { db, wal, wal_header })
    }

    /// The token: [`TOKEN_VERSION`] and a 64-bit FNV-1a hash of the readings, in hex. Stable
    /// across processes and builds (no randomized hasher), so a client may keep one.
    pub fn token(&self) -> String {
        let text = format!("db={}\nwal={}\nhdr={}", self.db.describe(), self.wal.describe(), self.wal_header.as_deref().unwrap_or("-"));
        let mut out = format!("{TOKEN_VERSION}-");
        let _ = write!(out, "{:016x}", fnv1a(text.as_bytes()));
        out
    }

    /// Whether a poller holding `token` has seen this state.
    pub fn same_as(&self, token: &str) -> bool {
        self.token() == token
    }
}

/// `text` without its [`STAMP_PREFIX`] lines.
pub fn strip(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines().filter(|l| !l.trim_start().starts_with(STAMP_PREFIX)) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readings(db: &str, wal: &str, hdr: Option<&str>) -> String {
        let mut s = format!("{STAMP_PREFIX}db {db}\n{STAMP_PREFIX}wal {wal}\n");
        if let Some(h) = hdr {
            s.push_str(&format!("{STAMP_PREFIX}walhdr {h}\n"));
        }
        s
    }

    fn token(db: &str, wal: &str, hdr: Option<&str>) -> String {
        DbStamp::parse(&readings(db, wal, hdr)).expect("readings").token()
    }

    const DB: &str = "8192 2026-12-04 10:00:00.123456789 +0000";
    const WAL: &str = "94792 2026-12-04 10:00:03.000000001 +0000";
    const HDR: &str = "2873413390 32";

    #[test]
    fn an_unchanged_database_keeps_its_token() {
        let a = token(DB, WAL, Some(HDR));
        assert_eq!(a, token(DB, WAL, Some(HDR)));
        assert!(a.starts_with("v1-") && a.len() == 3 + 16, "{a}");
        assert!(DbStamp::parse(&readings(DB, WAL, Some(HDR))).expect("stamp").same_as(&a));
    }

    #[test]
    fn a_wal_append_changes_the_token() {
        let before = token(DB, WAL, Some(HDR));
        // A commit appends a frame (4096 bytes and its 24-byte header).
        assert_ne!(before, token(DB, "98912 2026-12-04 10:00:06.000000001 +0000", Some(HDR)));
        // The same size (frames rewritten after a restart) but a later write still differs.
        assert_ne!(before, token(DB, "94792 2026-12-04 10:00:03.500000000 +0000", Some(HDR)));
    }

    #[test]
    fn a_checkpoint_or_wal_restart_changes_the_token() {
        let before = token(DB, WAL, Some(HDR));
        // A truncating checkpoint: the main file is written, the WAL emptied.
        assert_ne!(before, token("12288 2026-12-04 10:00:09.000000000 +0000", "0 2026-12-04 10:00:09.000000000 +0000", None));
        // A restart: same size and time (a coarse clock), a new header.
        assert_ne!(before, token(DB, WAL, Some("1029384756 32")));
        // The WAL going away (the last connection closed).
        assert_ne!(before, token(DB, "none", None));
    }

    #[test]
    fn a_rollback_journal_database_changes_with_its_main_file() {
        let a = token(DB, "none", None);
        assert_eq!(a, token(DB, "none", None));
        assert_ne!(a, token("8192 2026-12-04 10:00:01.000000000 +0000", "none", None));
    }

    #[test]
    fn bsd_stat_readings_work_too() {
        let a = token("8192 1733306400.123456789", "94792 1733306403.000000001", Some(HDR));
        assert_eq!(a, token("8192 1733306400.123456789", "94792 1733306403.000000001", Some(HDR)));
        assert_ne!(a, token("8192 1733306400.123456789", "94800 1733306404.000000001", Some(HDR)));
    }

    #[test]
    fn missing_or_garbled_readings_give_no_token() {
        assert_eq!(DbStamp::parse(""), None);
        assert_eq!(DbStamp::parse(&format!("{STAMP_PREFIX}db {DB}\n")), None, "no WAL reading");
        assert_eq!(DbStamp::parse(&readings("none", "none", None)), None, "no database");
        assert_eq!(DbStamp::parse(&readings("lots 2026", WAL, None)), None);
        assert_eq!(DbStamp::parse(&readings("8192", WAL, None)), None, "no time");
    }

    #[test]
    fn other_lines_are_skipped_and_a_stale_header_without_a_wal_is_ignored() {
        let text = format!("noise\n{}sqlite3 said something\n", readings(DB, "none", Some(HDR)));
        let stamp = DbStamp::parse(&text).expect("stamp");
        assert_eq!(stamp.wal_header, None);
        assert_eq!(stamp.token(), token(DB, "none", None));
        // The checksum's spacing doesn't matter.
        assert_eq!(token(DB, WAL, Some("2873413390   32")), token(DB, WAL, Some(HDR)));
    }

    #[test]
    fn strip_drops_only_the_readings() {
        let text = format!("{}Error: no such table: t\nsimee-exit:1\n", readings(DB, WAL, Some(HDR)));
        assert_eq!(strip(&text), "Error: no such table: t\nsimee-exit:1\n");
    }

    #[test]
    fn the_token_is_stable_across_builds() {
        // FNV-1a, not std's randomized hasher: a client may keep a token across server restarts.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
