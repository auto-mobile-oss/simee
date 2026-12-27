//! Performance history, kept twice (#664): a compact time-series store queryable by device, metric
//! and time range, and in-depth records (capture artifacts, detailed events) that link to it by
//! device and span. Both live under `~/.simee/perf/` (`%LOCALAPPDATA%\simee\perf\` on Windows; [`store::Store::default_root`]):
//!
//! ```text
//! series/<device>/{raw,10s,1m}/<start>.seg   Gorilla-style blocks (codec), one tier each (tier)
//! series/<device>/writer.lock                the one writer's lock (store::Writer)
//! records/<device>/<id>/manifest.json        a record and its artifact (record)
//! records/index.jsonl                        every manifest, append-only
//! baselines/<device>/<name>.json             saved windows a check compares with (baseline)
//! retention.json                             how long each tier and the records are kept
//! ```
//!
//! Raw samples are kept 24 h, 10 s rollups (min, max, mean, p95, count) 7 days and 1 min rollups
//! 90 days, by default. The format and its measured costs: docs/research/perf-store.md. Budgets,
//! baselines and the checks over them (#670) are [`budget`], [`baseline`] and [`stats`].
//!
//! Unlike the rest of this crate, this module reads and writes files: it is the store's whole
//! logic, tested against temporary directories, so every front end (the API, the desktop) shares
//! one implementation.
//!
//! Records hold heap dumps and traces (app memory: tokens, user data), so the store is private:
//! its directories are made (or repaired to) 0700 and its files 0600 ([`private_dir`],
//! [`private_file`]). Windows has no modes; the user's profile directory's ACL keeps it theirs.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use crate::hostfs::OpenOptionsExt;

pub mod baseline;
pub mod budget;
pub mod codec;
pub mod feed;
pub mod live;
pub mod record;
pub mod stats;
pub mod store;
pub mod tier;

/// The metric names both platforms share, with their units. Platform-specific detail goes under
/// `native.` (`native.ios.hitches`, `native.android.jank_pct`).
pub const METRICS: &[(&str, &str)] = &[
    ("frames.fps", "frames/s"),
    ("frames.long", "frames"),
    ("frames.still", "1 while nothing moves"),
    ("cpu.pct", "% of a core"),
    ("mem.footprint", "bytes"),
    ("energy.w", "W"),
    ("host.load_per_cpu", "runnable tasks/CPU"),
];

/// The unit of a shared metric.
pub fn unit(metric: &str) -> Option<&'static str> {
    METRICS.iter().find(|(m, _)| *m == metric).map(|(_, u)| *u)
}

/// Whether `name` is a metric name: 1 to 64 lowercase letters, digits, `.` and `_`, starting with a
/// letter.
pub fn valid_metric(name: &str) -> bool {
    name.len() <= codec::MAX_METRIC
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_')
}

/// Whether `id` can name a device's directory: a UDID or an AVD name (letters, digits, `.`, `_` and
/// `-`, not starting with `.`), at most 128 bytes.
pub fn valid_device(id: &str) -> bool {
    (1..=128).contains(&id.len()) && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Makes `dir` (and its missing parents) and makes it this user's alone: 0700, repaired if it
/// exists with group or other bits. Fails when it exists and isn't a directory (a symlink to a
/// directory is that directory).
pub fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    // Follows a symlink: a root linked to another volume is that volume's directory.
    let meta = fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(format!("{} isn't a directory", dir.display())));
    }
    #[cfg(unix)]
    {
        use crate::hostfs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Options that create a file only this user can read (0600).
pub fn private_file() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.mode(0o600);
    o
}

/// Flushes `dir`'s entries (a rename, a new file) to disk, where the host can (unix; Windows
/// can't open a directory as a file, and its renames are journaled).
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    #[cfg(not(unix))]
    let _ = dir;
}

/// Replaces `path` with `bytes` so a crash or power loss leaves the old file or the new one, never
/// an empty or partial one: a private temporary file beside it, synced, renamed over it, then the
/// directory synced.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other(format!("{} has no directory", path.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut f = private_file().write(true).create(true).truncate(true).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    sync_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for m in ["frames.fps", "native.ios.hitches", "cpu.pct"] {
            assert!(valid_metric(m), "{m}");
        }
        for m in ["", "CPU", "1cpu", "cpu pct", "cpu/pct", &"a".repeat(65)] {
            assert!(!valid_metric(m), "{m}");
        }
        for d in ["8B529975-BB5F-4ED5-8309-0FF04764BAE6", "Pixel_9_API_36", "pixel.fold"] {
            assert!(valid_device(d), "{d}");
        }
        for d in ["", "..", ".hidden", "a/b", "a\\b", "a b"] {
            assert!(!valid_device(d), "{d}");
        }
        assert_eq!(unit("energy.w"), Some("W"));
        assert_eq!(unit("native.x"), None);
    }

    #[test]
    fn the_store_is_private() {
        let root = std::env::temp_dir().join(format!("simee-perf-private-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let file = root.join("f.json");
        replace_file(&file, b"one").expect("write");
        replace_file(&file, b"two").expect("replace");
        assert_eq!(fs::read(&file).expect("read"), b"two");
        assert_eq!(fs::read_dir(&root).expect("dir").count(), 1, "no temporary file left");
        assert!(private_dir(&file).is_err(), "a file isn't a directory");
        #[cfg(unix)]
        {
            use crate::hostfs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("loosen");
            private_dir(&root).expect("repair");
            let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&root), 0o700);
            assert_eq!(mode(&file), 0o600);
            private_dir(&root.join("a").join("b")).expect("nested");
            assert_eq!(mode(&root.join("a").join("b")), 0o700);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
