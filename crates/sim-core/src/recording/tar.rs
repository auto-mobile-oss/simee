//! A POSIX ustar archive, written as a stream (`recording_export {format: "bundle"}`, #1051): a
//! 512-byte header per regular file, its bytes padded to 512, and two zero blocks at the end. Names
//! longer than the header's 100 bytes go in its 155-byte prefix, split at a `/`. No owner names,
//! links or extended headers (directories are typeflag `5` entries): what any `tar` and any unpacker reads. [`entries`] reads one back.

use std::io::{self, Read, Write};

const BLOCK: usize = 512;
/// The largest size the header's 11 octal digits hold (8 GiB less one byte).
pub const MAX_SIZE: u64 = 0o777_7777_7777;

/// Writes an archive to `W`, one file at a time.
pub struct Builder<W: Write> {
    out: W,
}

impl<W: Write> Builder<W> {
    pub fn new(out: W) -> Self {
        Self { out }
    }

    /// Adds `path` (relative, `/`-separated) with `size` bytes read from `data`, mode 0600 and
    /// modification time `mtime` (Unix seconds). `data` must yield exactly `size` bytes.
    /// `between` runs between chunks of a large file: its error ends the archive (a cancel).
    pub fn append(
        &mut self,
        path: &str,
        size: u64,
        mtime: u64,
        data: &mut dyn Read,
        between: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        self.out.write_all(&header(path, size, mtime, b'0')?)?;
        let mut left = size;
        let mut buf = vec![0u8; 64 << 10];
        while left > 0 {
            between()?;
            let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
            let n = data.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{path}: ended {left} bytes short of its size")));
            }
            self.out.write_all(&buf[..n])?;
            left -= n as u64;
        }
        self.pad(size)
    }

    /// Adds the directory `path` (relative, `/`-separated): a typeflag `5` entry, mode 0700, no content.
    pub fn append_dir(&mut self, path: &str, mtime: u64) -> io::Result<()> {
        self.out.write_all(&header(path, 0, mtime, b'5')?)
    }

    /// Adds `path` with `bytes` as its content.
    pub fn append_bytes(&mut self, path: &str, mtime: u64, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(&header(path, bytes.len() as u64, mtime, b'0')?)?;
        self.out.write_all(bytes)?;
        self.pad(bytes.len() as u64)
    }

    fn pad(&mut self, size: u64) -> io::Result<()> {
        let rem = usize::try_from(size % BLOCK as u64).unwrap_or(0);
        if rem > 0 {
            self.out.write_all(&[0u8; BLOCK][..BLOCK - rem])?;
        }
        Ok(())
    }

    /// Ends the archive (two zero blocks) and hands the writer back.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0u8; 2 * BLOCK])?;
        Ok(self.out)
    }
}

/// Whether `path` is one a ustar header holds: relative, and short enough for name plus prefix.
pub fn fits(path: &str) -> bool {
    header(path, 0, 0, b'0').is_ok()
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// `n` as `width - 1` octal digits and a NUL.
fn octal(field: &mut [u8], n: u64) {
    let digits = field.len() - 1;
    let text = format!("{n:0digits$o}");
    field[..digits].copy_from_slice(text.as_bytes());
    field[digits] = 0;
}

/// A ustar header: a regular file (`b'0'`) or a directory (`b'5'`).
fn header(path: &str, size: u64, mtime: u64, flag: u8) -> io::Result<[u8; BLOCK]> {
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p.is_empty() || p == "." || p == "..") || path.contains('\0') {
        return Err(invalid(format!("tar: `{path}` isn't a relative path")));
    }
    if size > MAX_SIZE {
        return Err(invalid(format!("tar: {path} is {size} bytes, more than a ustar header holds")));
    }
    let (prefix, name) = split(path).ok_or_else(|| invalid(format!("tar: `{path}` is too long for a ustar name")))?;
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name.as_bytes());
    octal(&mut h[100..108], if flag == b'5' { 0o700 } else { 0o600 });
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime.min(0o777_7777_7777));
    h[156] = flag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    // The checksum is the bytes' sum with its own field read as spaces.
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(text.as_bytes());
    Ok(h)
}

/// `path` as the header's `(prefix, name)`: the name alone when it fits in 100 bytes, else split at
/// the last `/` that leaves a prefix of at most 155 bytes and a name of at most 100.
fn split(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some(("", path));
    }
    path.rmatch_indices('/').map(|(i, _)| i).find(|&i| i <= 155 && path.len() - i - 1 <= 100).map(|i| (&path[..i], &path[i + 1..]))
}

/// The files of a ustar archive in order, `(path, bytes)` (a directory's path ends in `/`); an error for a header whose checksum
/// doesn't hold or a file that runs past the end.
pub fn entries(archive: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("tar: {why}"));
    let field = |h: &[u8], r: std::ops::Range<usize>| -> String {
        let f = &h[r];
        String::from_utf8_lossy(&f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())]).into_owned()
    };
    let num = |h: &[u8], r: std::ops::Range<usize>| -> io::Result<u64> {
        let s = field(h, r);
        u64::from_str_radix(s.trim_matches([' ', '\0']), 8).map_err(|_| bad("a number field isn't octal"))
    };
    let mut out = Vec::new();
    let mut at = 0;
    while at + BLOCK <= archive.len() {
        let h = &archive[at..at + BLOCK];
        if h.iter().all(|&b| b == 0) {
            return Ok(out);
        }
        let mut copy = [0u8; BLOCK];
        copy.copy_from_slice(h);
        copy[148..156].fill(b' ');
        let sum: u64 = copy.iter().map(|&b| u64::from(b)).sum();
        if num(h, 148..156)? != sum {
            return Err(bad("a header's checksum doesn't match"));
        }
        let (name, prefix) = (field(h, 0..100), field(h, 345..500));
        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let size = usize::try_from(num(h, 124..136)?).map_err(|_| bad("a size too large"))?;
        let start = at + BLOCK;
        let end = start.checked_add(size).filter(|&e| e <= archive.len()).ok_or_else(|| bad("a file runs past the end"))?;
        // A directory reads back with a trailing `/` and no bytes.
        let path = if h[156] == b'5' { format!("{path}/") } else { path };
        out.push((path, archive[start..end].to_vec()));
        at = start + size.div_ceil(BLOCK) * BLOCK;
    }
    Err(bad("the archive has no end blocks"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = Builder::new(Vec::new());
        for (path, bytes) in files {
            b.append_bytes(path, 1_795_000_000, bytes).unwrap();
        }
        b.finish().unwrap()
    }

    #[test]
    fn a_directory_is_a_typeflag_5_entry_with_no_bytes() {
        let mut b = Builder::new(Vec::new());
        b.append_dir("rec-1/a.trace", 1_795_000_000).unwrap();
        b.append_bytes("rec-1/a.trace/f", 1_795_000_000, b"x").unwrap();
        let archive = b.finish().unwrap();
        assert_eq!(archive[156], b'5');
        let got = entries(&archive).unwrap();
        assert_eq!(got, [("rec-1/a.trace/".to_owned(), Vec::new()), ("rec-1/a.trace/f".to_owned(), b"x".to_vec())]);
        assert!(Builder::new(Vec::new()).append_dir("../x", 0).is_err());
        assert!(fits("a/b") && !fits(&format!("{}/x", "d".repeat(300))) && !fits("/abs"));
    }

    #[test]
    fn files_read_back_in_order_padded_to_blocks() {
        let long = format!("rec-1/{}/{}.jsonl", "d".repeat(90), "n".repeat(80));
        let files: Vec<(&str, &[u8])> = vec![("rec-1/manifest.json", b"{}"), ("rec-1/empty", b""), (&long, &[7u8; 1000])];
        let archive = build(&files);
        assert_eq!(archive.len() % BLOCK, 0);
        // Three headers, 1 + 0 + 2 blocks of data, two end blocks.
        assert_eq!(archive.len(), (3 + 3 + 2) * BLOCK);
        let back = entries(&archive).unwrap();
        let names: Vec<&str> = back.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["rec-1/manifest.json", "rec-1/empty", long.as_str()]);
        assert_eq!(back[2].1, vec![7u8; 1000]);
    }

    #[test]
    fn a_streamed_file_is_read_in_chunks_and_between_can_stop_it() {
        let data = vec![1u8; 200_000];
        let mut b = Builder::new(Vec::new());
        let mut calls = 0;
        b.append("big", data.len() as u64, 0, &mut data.as_slice(), &mut || {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert!(calls >= 4, "{calls}");
        assert_eq!(entries(&b.finish().unwrap()).unwrap()[0].1.len(), 200_000);
        let mut b = Builder::new(Vec::new());
        let err = b.append("big", 10, 0, &mut [0u8; 10].as_slice(), &mut || Err(io::Error::other("canceled"))).unwrap_err();
        assert_eq!(err.to_string(), "canceled");
        let err = b.append("short", 10, 0, &mut [0u8; 3].as_slice(), &mut || Ok(())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn names_that_are_not_relative_paths_or_dont_fit_are_refused() {
        let mut b = Builder::new(Vec::new());
        for bad in ["", "/abs", "a/../b", "a//b", "./a", &"x".repeat(101), &format!("{}/{}", "p".repeat(200), "n")] {
            assert!(b.append_bytes(bad, 0, b"").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_corrupt_header_or_a_short_archive_is_an_error() {
        let mut archive = build(&[("a", b"hello")]);
        assert!(entries(&archive[..BLOCK + 2]).is_err(), "a file past the end");
        archive[0] = b'b';
        assert!(entries(&archive).unwrap_err().to_string().contains("checksum"));
    }

    /// The host's `tar` lists and extracts what [`Builder`] wrote, when there is one.
    #[cfg(unix)]
    #[test]
    fn the_hosts_tar_reads_it() {
        let dir = std::env::temp_dir().join(format!("simee-tar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let long = format!("rec-1/{}/{}.jsonl", "d".repeat(90), "n".repeat(80));
        std::fs::write(dir.join("a.tar"), build(&[("rec-1/manifest.json", b"{\"id\":1}"), (&long, b"line\n")])).unwrap();
        let listed = std::process::Command::new("tar").arg("-tf").arg(dir.join("a.tar")).output();
        let Ok(listed) = listed else {
            eprintln!("SKIP: no tar on this host");
            return;
        };
        assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
        assert_eq!(String::from_utf8_lossy(&listed.stdout).lines().collect::<Vec<_>>(), ["rec-1/manifest.json", long.as_str()]);
        let ok = std::process::Command::new("tar").arg("-xf").arg(dir.join("a.tar")).arg("-C").arg(&dir).status().unwrap();
        assert!(ok.success());
        assert_eq!(std::fs::read_to_string(dir.join(&long)).unwrap(), "line\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
