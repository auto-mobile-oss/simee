//! A shared download cache (#3673): a directory of archives named by their sha1, on a network
//! share or a CI cache path, so a farm of N hosts fetches each archive once. [`lookup`] verifies
//! an entry (size, then sha1) and evicts one that fails; [`store`] writes an entry to a temporary
//! name and renames it, so hosts writing the same archive at once never expose a partial file;
//! [`evict_to`] trims the directory to a size cap, least recently used first.

use crate::{Result, io, sha1_file};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The environment variable that names the cache directory.
pub const ENV: &str = "SIMEE_SDK_CACHE";

/// The cache directory the environment names, if any.
pub fn from_env() -> Option<PathBuf> {
    std::env::var_os(ENV).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Where the archive with `sha1` lives in `cache`.
pub fn entry(cache: &Path, sha1: &str) -> PathBuf {
    cache.join(sha1.to_ascii_lowercase())
}

/// What a [`lookup`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    /// A verified archive.
    Hit(PathBuf),
    /// No entry.
    Miss,
    /// An entry whose size or sha1 was wrong; it has been removed.
    Evicted,
}

/// The cached archive for `sha1` of `size` bytes. A hit's modification time is bumped, which is
/// what [`evict_to`] orders by.
pub fn lookup(cache: &Path, sha1: &str, size: u64) -> Result<Lookup> {
    let path = entry(cache, sha1);
    let len = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return Ok(Lookup::Miss),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Lookup::Miss),
        Err(e) => return Err(io(&path)(e)),
    };
    let good = len == size && sha1_file(&path).map_err(io(&path))?.eq_ignore_ascii_case(sha1);
    if !good {
        // A concurrent evictor may have got there first.
        let _ = std::fs::remove_file(&path);
        return Ok(Lookup::Evicted);
    }
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
    Ok(Lookup::Hit(path))
}

/// Copies the verified archive at `archive` into `cache` as the entry for `sha1`, through a
/// temporary file and a rename. An entry that is already there stays.
pub fn store(cache: &Path, sha1: &str, archive: &Path) -> Result<()> {
    std::fs::create_dir_all(cache).map_err(io(cache))?;
    let dest = entry(cache, sha1);
    if dest.is_file() {
        return Ok(());
    }
    let tmp = cache.join(format!(".tmp-{}-{}", std::process::id(), crate::stage::unique()));
    if let Err(e) = std::fs::copy(archive, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(&tmp)(e));
    }
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(&dest)(e)
    })
}

/// Removes the least recently used entries until the cache holds at most `cap` bytes. Returns
/// the bytes freed. Temporary files of a writer still running are left alone.
pub fn evict_to(cache: &Path, cap: u64) -> Result<u64> {
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let read = match std::fs::read_dir(cache) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io(cache)(e)),
    };
    for e in read.flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if let Ok(m) = e.metadata()
            && m.is_file()
        {
            entries.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path()));
        }
    }
    let mut total: u64 = entries.iter().map(|e| e.1).sum();
    entries.sort();
    let mut freed = 0;
    for (_, len, path) in entries {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            freed += len;
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-sdk-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn sha(bytes: &[u8]) -> String {
        sha1_smol::Sha1::from(bytes).digest().to_string()
    }

    #[test]
    fn a_good_entry_is_a_hit_and_a_missing_one_a_miss() {
        let dir = scratch("hit");
        let (cache, src) = (dir.join("cache"), dir.join("a.zip"));
        std::fs::write(&src, b"archive").expect("write");
        assert_eq!(lookup(&cache, &sha(b"archive"), 7).expect("lookup"), Lookup::Miss);
        store(&cache, &sha(b"archive"), &src).expect("store");
        assert_eq!(lookup(&cache, &sha(b"archive"), 7).expect("lookup"), Lookup::Hit(entry(&cache, &sha(b"archive"))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bad_sha1_or_size_is_evicted() {
        let dir = scratch("bad");
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).expect("cache");
        let want = sha(b"archive");
        std::fs::write(entry(&cache, &want), b"tampered").expect("write");
        assert_eq!(lookup(&cache, &want, 7).expect("size"), Lookup::Evicted);
        assert!(!entry(&cache, &want).exists());
        std::fs::write(entry(&cache, &want), b"archivf").expect("write");
        assert_eq!(lookup(&cache, &want, 7).expect("sha1"), Lookup::Evicted);
        assert!(!entry(&cache, &want).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_stores_of_one_archive_leave_one_complete_entry() {
        let dir = scratch("race");
        let (cache, src) = (dir.join("cache"), dir.join("a.zip"));
        let bytes = vec![7u8; 1 << 20];
        std::fs::write(&src, &bytes).expect("write");
        let want = sha(&bytes);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| store(&cache, &want, &src).expect("store"));
            }
        });
        let names: Vec<_> = std::fs::read_dir(&cache).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(&want)], "no temporary file is left");
        assert_eq!(lookup(&cache, &want, bytes.len() as u64).expect("lookup"), Lookup::Hit(entry(&cache, &want)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn eviction_drops_the_least_recently_used_first() {
        let dir = scratch("lru");
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).expect("cache");
        let now = SystemTime::now();
        for (name, age) in [("old", 300u64), ("mid", 200), ("new", 100)] {
            let p = cache.join(name);
            std::fs::write(&p, [0u8; 10]).expect("write");
            let f = std::fs::OpenOptions::new().write(true).open(&p).expect("open");
            f.set_modified(now - Duration::from_secs(age)).expect("mtime");
        }
        std::fs::write(cache.join(".tmp-1-1"), [0u8; 50]).expect("tmp");
        assert_eq!(evict_to(&cache, 20).expect("evict"), 10);
        assert!(!cache.join("old").exists() && cache.join("mid").exists() && cache.join("new").exists());
        assert!(cache.join(".tmp-1-1").exists(), "a writer's temporary file stays");
        assert_eq!(evict_to(&cache, 0).expect("evict"), 20);
        assert_eq!(evict_to(&dir.join("none"), 0).expect("absent"), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
