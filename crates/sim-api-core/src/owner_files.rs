//! Files only their owner can read, written beside their place and moved there whole: HAR exports, mock
//! rules, and what a recording exports.

/// Writes `data` to `path` through a new file only its owner can read (0600), renamed into place:
/// a file already at `path` is replaced, never written through with its own (wider) mode, and
/// a reader never sees half a file. `value` is serialized straight into the file; the result is
/// the file's size. With `replace: false` a file already at `path` is refused (`already exists`),
/// never renamed over, even when it appears while this one is written. Windows has no creation
/// modes ([`sim_core::hostfs`]): there the file has the access its directory gives new files.
pub fn write_owner_only(path: &std::path::Path, value: &impl serde::Serialize, replace: bool) -> Result<u64, String> {
    write_file_owner_only(path, replace, |w| serde_json::to_writer_pretty(w, value).map_err(std::io::Error::from))
}

/// [`write_owner_only`] for bytes already built.
pub fn write_bytes_owner_only(path: &std::path::Path, bytes: &[u8], replace: bool) -> Result<u64, String> {
    write_file_owner_only(path, replace, |w| std::io::Write::write_all(w, bytes))
}

/// A temp name beside `path` no other call in any process uses: pid and a per-process counter.
/// Open it with `create_new` and never delete one first, so concurrent writers to one `path`
/// can't touch each other's half-written file.
pub fn temp_beside(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut name = path.file_name().ok_or_else(|| format!("{}: name the file to write", path.display()))?.to_os_string();
    name.push(format!(".{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    Ok(path.with_file_name(name))
}

/// Puts the finished `tmp` at `path`: renamed over what is there, or with `replace: false` linked
/// there (which fails if anything is, atomically) and `tmp` removed.
pub fn publish(tmp: &std::path::Path, path: &std::path::Path, replace: bool) -> std::io::Result<()> {
    if replace {
        return std::fs::rename(tmp, path);
    }
    std::fs::hard_link(tmp, path)?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

/// Refuses an existing `path` for a write that must not replace it.
pub fn refuse_existing(path: &std::path::Path, replace: bool) -> Result<(), String> {
    if !replace && path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists: pick another name, or pass `replace: true`", path.display()));
    }
    Ok(())
}

/// Writes `path` (readable by its owner only) through `fill`, beside it first and renamed over it
/// when whole: an error leaves nothing at `path`. Its size.
pub fn write_file_owner_only(
    path: &std::path::Path,
    replace: bool,
    fill: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>,
) -> Result<u64, String> {
    use sim_core::hostfs::OpenOptionsExt as _;
    use std::io::Write as _;
    if path.is_dir() {
        return Err(format!("{} is a directory: name the file to write", path.display()));
    }
    refuse_existing(path, replace)?;
    let tmp = temp_beside(path)?;
    let done = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|f| {
            let mut w = std::io::BufWriter::new(f);
            fill(&mut w)?;
            w.flush()?;
            let f = w.into_inner().map_err(std::io::IntoInnerError::into_error)?;
            f.sync_all()?;
            f.metadata().map(|m| m.len())
        })
        .and_then(|len| publish(&tmp, path, replace).map(|()| len));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists if !replace => {
            format!("{} already exists: pick another name, or pass `replace: true`", path.display())
        }
        _ => format!("writing {}: {e}", path.display()),
    })
}
