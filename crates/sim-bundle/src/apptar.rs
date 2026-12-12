//! An Android app's files as the guest's `tar` writes them (#174): read, filtered and written
//! again, so what goes into a bundle and what an import hands a root `tar` on the device has
//! passed one gate. Owner ids and modes travel in the headers untouched; SELinux labels don't (the
//! import's `restorecon` gives each file its policy label).
//!
//! The filter drops, and says it dropped, what a `tar -x` as root must never see: a path that is
//! absolute, has `..` or a character a bundle refuses, an entry beneath a symlink the archive made,
//! a symlink whose target is absolute or leads out of the archive's root, a hard link, a device
//! node, a pipe, and a path named twice. Reads GNU (`L`, `K`) and pax (`x`) long names, which the
//! guest's toybox and GNU tar write.

use std::collections::BTreeSet;
use std::io::{Read, Write};

use crate::{Error, Result, safe_path, safe_target};

const BLOCK: usize = 512;

/// The most dropped entries named in [`Filtered::dropped`]; the rest are counted.
pub const MAX_DROPPED: usize = 50;

/// What a filter keeps and leaves out.
#[derive(Clone, Copy, Debug)]
pub struct Policy<'a> {
    /// Only these paths (and what is under them), when set.
    pub keep: Option<&'a [&'a str]>,
    /// Top-level names left out whole: an app's caches, which it rebuilds, and its `lib` link.
    pub skip_top: &'a [&'a str],
    /// The most bytes of file data the archive may hold.
    pub max_bytes: u64,
}

/// What a filter did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filtered {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    /// File bytes written.
    pub bytes: u64,
    /// Each entry dropped, with why (at most [`MAX_DROPPED`]; the last says how many more).
    pub dropped: Vec<String>,
    /// The [`Policy::skip_top`] names that were there.
    pub left_out: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Symlink,
    Hardlink,
    Other,
}

struct Header {
    path: String,
    kind: Kind,
    mode: u32,
    uid: u64,
    gid: u64,
    size: u64,
    mtime: u64,
    target: String,
}

fn cstr(f: &[u8]) -> String {
    String::from_utf8_lossy(&f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())]).into_owned()
}

/// A numeric field: octal, or GNU's base-256 when the top bit is set.
fn number(f: &[u8]) -> Option<u64> {
    if f.first().is_some_and(|b| b & 0x80 != 0) {
        let mut n = u64::from(f[0] & 0x7f);
        for &b in &f[1..] {
            n = n.checked_mul(256)?.checked_add(u64::from(b))?;
        }
        return Some(n);
    }
    let text = std::str::from_utf8(f).ok()?;
    let digits = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if digits.is_empty() { Some(0) } else { u64::from_str_radix(digits, 8).ok() }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::Read(e)),
        }
    }
    Ok(got)
}

fn padding(size: u64) -> usize {
    ((BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64) as usize
}

/// Reads and drops `n` bytes and the padding after them.
fn skip(r: &mut impl Read, n: u64, what: &str) -> Result<()> {
    let total = n + padding(n) as u64;
    let copied = std::io::copy(&mut r.take(total), &mut std::io::sink()).map_err(Error::Read)?;
    if copied != total {
        return Err(Error::Tar(format!("{what}: the archive ends inside it")));
    }
    Ok(())
}

/// A small extended-header body (a long name, pax records), at most 1 MiB.
fn small(r: &mut impl Read, size: u64, what: &str) -> Result<Vec<u8>> {
    if size > 1 << 20 {
        return Err(Error::Tar(format!("{what}: an extended header of {size} bytes")));
    }
    let mut data = vec![0u8; size as usize];
    if read_full(r, &mut data)? != data.len() {
        return Err(Error::Tar(format!("{what}: the archive ends inside it")));
    }
    let pad = padding(size);
    let mut rest = [0u8; BLOCK];
    if read_full(r, &mut rest[..pad])? != pad {
        return Err(Error::Tar(format!("{what}: the archive ends inside its padding")));
    }
    Ok(data)
}

/// The `path`, `linkpath`, `uid`, `gid` and `size` records of a pax header body.
fn pax(body: &[u8], h: &mut Overrides) {
    let mut rest = body;
    while !rest.is_empty() {
        let Some(sp) = rest.iter().position(|&b| b == b' ') else { return };
        let Some(len) = std::str::from_utf8(&rest[..sp]).ok().and_then(|s| s.parse::<usize>().ok()) else { return };
        if len <= sp + 1 || len > rest.len() {
            return;
        }
        let record = &rest[sp + 1..len];
        rest = &rest[len..];
        let record = String::from_utf8_lossy(record);
        let Some((key, value)) = record.trim_end_matches('\n').split_once('=') else { continue };
        match key {
            "path" => h.path = Some(value.to_owned()),
            "linkpath" => h.target = Some(value.to_owned()),
            "uid" => h.uid = value.parse().ok(),
            "gid" => h.gid = value.parse().ok(),
            "size" => h.size = value.parse().ok(),
            _ => {}
        }
    }
}

#[derive(Default)]
struct Overrides {
    path: Option<String>,
    target: Option<String>,
    uid: Option<u64>,
    gid: Option<u64>,
    size: Option<u64>,
}

/// The next entry's header, or `None` at the end. A zero-length input is an empty archive.
fn next_header(r: &mut impl Read) -> Result<Option<Header>> {
    let mut over = Overrides::default();
    loop {
        let mut b = [0u8; BLOCK];
        match read_full(r, &mut b)? {
            0 => return Ok(None),
            BLOCK => {}
            _ => return Err(Error::Tar("the archive ends inside a header".into())),
        }
        if b.iter().all(|&x| x == 0) {
            return Ok(None);
        }
        let stored = number(&b[148..156]).ok_or_else(|| Error::Tar("bad header checksum field".into()))?;
        let sum: u64 = b.iter().enumerate().map(|(i, &x)| if (148..156).contains(&i) { 32 } else { u64::from(x) }).sum();
        if sum != stored {
            return Err(Error::Tar("header checksum mismatch".into()));
        }
        let name =
            if &b[257..262] == b"ustar" && b[345] != 0 { format!("{}/{}", cstr(&b[345..500]), cstr(&b[..100])) } else { cstr(&b[..100]) };
        let size = number(&b[124..136]).ok_or_else(|| Error::Tar(format!("{name}: bad size")))?;
        match b[156] {
            b'L' => over.path = Some(cstr(&small(r, size, "a long name")?)),
            b'K' => over.target = Some(cstr(&small(r, size, "a long link name")?)),
            b'x' => pax(&small(r, size, "a pax header")?, &mut over),
            b'g' => skip(r, size, "a global pax header")?,
            flag => {
                let kind = match flag {
                    b'0' | 0 | b'7' => Kind::File,
                    b'5' => Kind::Dir,
                    b'2' => Kind::Symlink,
                    b'1' => Kind::Hardlink,
                    _ => Kind::Other,
                };
                return Ok(Some(Header {
                    path: over.path.unwrap_or(name),
                    kind,
                    mode: (number(&b[100..108]).unwrap_or(0) & 0o7777) as u32,
                    uid: over.uid.or_else(|| number(&b[108..116])).unwrap_or(0),
                    gid: over.gid.or_else(|| number(&b[116..124])).unwrap_or(0),
                    size: over.size.unwrap_or(size),
                    mtime: number(&b[136..148]).unwrap_or(0),
                    target: over.target.unwrap_or_else(|| cstr(&b[157..257])),
                }));
            }
        }
    }
}

fn octal(field: &mut [u8], n: u64) {
    let last = field.len() - 1;
    field[..last].copy_from_slice(format!("{n:0last$o}").as_bytes());
    field[last] = 0;
}

/// A ustar header; `name` and `target` fit their fields (long ones go in `L` and `K` entries).
/// What a header says of an entry besides its name, type and size.
#[derive(Clone, Copy)]
struct Meta {
    mode: u32,
    uid: u64,
    gid: u64,
    mtime: u64,
}

fn block(name: &[u8], flag: u8, m: Meta, size: u64, target: &[u8]) -> [u8; BLOCK] {
    let Meta { mode, uid, gid, mtime } = m;
    let mut h = [0u8; BLOCK];
    let (prefix, base) = split_name(name).unwrap_or_else(|| (&[], &name[..100]));
    h[..base.len()].copy_from_slice(base);
    h[345..345 + prefix.len()].copy_from_slice(prefix);
    octal(&mut h[100..108], u64::from(mode));
    // Ids past 7 octal digits don't fit: the number's low bits, which a root extract then fixes with its own chown.
    octal(&mut h[108..116], uid & 0o7_777_777);
    octal(&mut h[116..124], gid & 0o7_777_777);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime);
    h[156] = flag;
    h[157..157 + target.len()].copy_from_slice(target);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

/// `name` as ustar's prefix and name, splitting at a `/` when it is over 100 bytes; `None` when
/// no split fits (it then goes in a GNU long-name entry).
fn split_name(name: &[u8]) -> Option<(&[u8], &[u8])> {
    if name.len() <= 100 {
        return Some((&[], name));
    }
    let i = name.iter().enumerate().rev().find(|&(i, &c)| c == b'/' && i > 0 && i <= 155 && name.len() - i - 1 <= 100)?.0;
    Some((&name[..i], &name[i + 1..]))
}

fn write_all(out: &mut impl Write, data: &[u8]) -> Result<()> {
    out.write_all(data).map_err(Error::Write)
}

fn long(out: &mut impl Write, flag: u8, text: &str) -> Result<()> {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    write_all(out, &block(b"././@LongLink", flag, Meta { mode: 0o644, uid: 0, gid: 0, mtime: 0 }, data.len() as u64, b""))?;
    write_all(out, &data)?;
    write_all(out, &vec![0u8; padding(data.len() as u64)])
}

/// Whether a symlink at `path` (relative to the archive's root) to `target` stays inside it: the
/// target is relative, and its `..`s (all leading) don't climb past the root from the link's own
/// directory.
pub fn link_stays_inside(path: &str, target: &str) -> bool {
    if !safe_target(target) || target.starts_with('/') {
        return false;
    }
    let depth = path.matches('/').count();
    let mut up = 0;
    let mut climbing = true;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." if climbing => up += 1,
            ".." => return false,
            _ => climbing = false,
        }
    }
    up <= depth
}

fn reject(out: &mut Filtered, input: &mut impl Read, raw: &str, data: u64, why: &str) -> Result<()> {
    drop_note(out, format!("{raw} ({why})"));
    skip(input, data, raw)
}

/// One entry of an archive, as [`list`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub path: String,
    /// `file`, `dir`, `symlink`, `hardlink` or `other`.
    pub kind: &'static str,
    pub mode: u32,
    pub uid: u64,
    pub gid: u64,
    pub size: u64,
    pub target: String,
}

/// The entries of the archive `input`, in order (no data is kept).
pub fn list(mut input: impl Read) -> Result<Vec<Listed>> {
    let mut out = Vec::new();
    while let Some(h) = next_header(&mut input)? {
        let data = if matches!(h.kind, Kind::File | Kind::Other) { h.size } else { 0 };
        skip(&mut input, data, &h.path)?;
        let kind = match h.kind {
            Kind::File => "file",
            Kind::Dir => "dir",
            Kind::Symlink => "symlink",
            Kind::Hardlink => "hardlink",
            Kind::Other => "other",
        };
        out.push(Listed { path: h.path, kind, mode: h.mode, uid: h.uid, gid: h.gid, size: h.size, target: h.target });
    }
    Ok(out)
}

fn drop_note(out: &mut Filtered, what: String) {
    match out.dropped.len() {
        n if n < MAX_DROPPED => out.dropped.push(what),
        MAX_DROPPED => out.dropped.push("and more".into()),
        _ => {}
    }
}

/// Reads the archive `input` and writes the entries `policy` keeps to `output` as a new archive
/// (its end blocks included), returning what was kept and dropped.
pub fn filter(mut input: impl Read, mut output: impl Write, policy: &Policy) -> Result<Filtered> {
    let mut out = Filtered::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut links: BTreeSet<String> = BTreeSet::new();
    while let Some(h) = next_header(&mut input)? {
        let raw = h.path.clone();
        let path = raw.trim_start_matches("./").trim_end_matches('/').to_owned();
        let data = if h.kind == Kind::File || h.kind == Kind::Other { h.size } else { 0 };
        if path.is_empty() || path == "." {
            skip(&mut input, data, &raw)?;
            continue;
        }
        if let Some(top) = policy.skip_top.iter().find(|t| path == **t || path.strip_prefix(**t).is_some_and(|r| r.starts_with('/'))) {
            out.left_out.insert((*top).to_owned());
            skip(&mut input, data, &raw)?;
            continue;
        }
        if let Some(keep) = policy.keep
            && !keep.iter().any(|k| path == *k || path.strip_prefix(*k).is_some_and(|r| r.starts_with('/')))
        {
            skip(&mut input, data, &raw)?;
            continue;
        }
        if !safe_path(&path) {
            reject(&mut out, &mut input, &raw, data, "a path a bundle can't hold")?;
            continue;
        }
        let mut ancestor = String::new();
        let mut through = None;
        for part in path.split('/').take(path.matches('/').count()) {
            if !ancestor.is_empty() {
                ancestor.push('/');
            }
            ancestor.push_str(part);
            if links.contains(&ancestor) {
                through = Some(ancestor.clone());
                break;
            }
        }
        if let Some(link) = through {
            reject(&mut out, &mut input, &raw, data, &format!("under the symlink {link}"))?;
            continue;
        }
        if !seen.insert(path.clone()) {
            reject(&mut out, &mut input, &raw, data, "named twice")?;
            continue;
        }
        match h.kind {
            Kind::Hardlink => reject(&mut out, &mut input, &raw, data, "a hard link")?,
            Kind::Other => reject(&mut out, &mut input, &raw, data, "a device node, pipe or other special file")?,
            Kind::Symlink if !link_stays_inside(&path, &h.target) => {
                reject(&mut out, &mut input, &raw, data, &format!("a symlink to {}, which isn't inside the app's files", h.target))?;
            }
            Kind::Symlink => {
                if h.target.len() > 100 {
                    long(&mut output, b'K', &h.target)?;
                }
                if split_name(path.as_bytes()).is_none() {
                    long(&mut output, b'L', &path)?;
                }
                let t = &h.target.as_bytes()[..h.target.len().min(100)];
                write_all(&mut output, &block(path.as_bytes(), b'2', Meta { mode: h.mode, uid: h.uid, gid: h.gid, mtime: h.mtime }, 0, t))?;
                links.insert(path);
                out.symlinks += 1;
            }
            Kind::Dir | Kind::File => {
                if h.kind == Kind::File {
                    out.bytes = out.bytes.saturating_add(h.size);
                    if out.bytes > policy.max_bytes {
                        return Err(Error::Refused(format!(
                            "the app's files are more than {} MiB, the most one bundle part holds",
                            policy.max_bytes >> 20
                        )));
                    }
                }
                if split_name(path.as_bytes()).is_none() {
                    long(&mut output, b'L', &path)?;
                }
                let flag = if h.kind == Kind::Dir { b'5' } else { b'0' };
                write_all(
                    &mut output,
                    &block(path.as_bytes(), flag, Meta { mode: h.mode, uid: h.uid, gid: h.gid, mtime: h.mtime }, data, b""),
                )?;
                if h.kind == Kind::File {
                    let copied = std::io::copy(&mut (&mut input).take(h.size), &mut output).map_err(Error::Write)?;
                    if copied != h.size {
                        return Err(Error::Tar(format!("{raw}: the archive ends inside it")));
                    }
                    let pad = padding(h.size);
                    let mut rest = [0u8; BLOCK];
                    if read_full(&mut input, &mut rest[..pad])? != pad {
                        return Err(Error::Tar(format!("{raw}: the archive ends inside its padding")));
                    }
                    write_all(&mut output, &vec![0u8; pad])?;
                    out.files += 1;
                } else {
                    out.dirs += 1;
                }
            }
        }
    }
    write_all(&mut output, &[0u8; 2 * BLOCK])?;
    output.flush().map_err(Error::Write)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry to build: (name, flag, mode, uid, gid, data or link target).
    type Spec<'a> = (&'a str, u8, u32, u64, u64, &'a [u8]);

    /// An archive of `entries`.
    pub(crate) fn archive(entries: &[Spec]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, flag, mode, uid, gid, data) in entries {
            if name.len() > 100 {
                long(&mut out, b'L', name).expect("long");
            }
            let (size, target): (u64, &[u8]) = if *flag == b'0' { (data.len() as u64, b"") } else { (0, data) };
            out.extend_from_slice(&block(
                name.as_bytes(),
                *flag,
                Meta { mode: *mode, uid: *uid, gid: *gid, mtime: 1_700_000_000 },
                size,
                target,
            ));
            if *flag == b'0' {
                out.extend_from_slice(data);
                out.extend(std::iter::repeat_n(0u8, padding(data.len() as u64)));
            }
        }
        out.extend_from_slice(&[0u8; 2 * BLOCK]);
        out
    }

    const POLICY: Policy = Policy { keep: None, skip_top: &["cache", "code_cache", "lib"], max_bytes: 1 << 20 };

    fn run(input: &[u8], policy: &Policy) -> (Vec<u8>, Filtered) {
        let mut out = Vec::new();
        let f = filter(input, &mut out, policy).expect("filter");
        (out, f)
    }

    fn names(archive: &[u8]) -> Vec<(String, u32, u64, u64)> {
        let mut r = archive;
        let mut out = Vec::new();
        while let Some(h) = next_header(&mut r).expect("header") {
            skip(&mut r, if h.kind == Kind::File { h.size } else { 0 }, &h.path).expect("skip");
            out.push((h.path, h.mode, h.uid, h.gid));
        }
        out
    }

    #[test]
    fn keeps_files_with_their_owner_and_mode() {
        let a = archive(&[
            ("./", b'5', 0o771, 10123, 10123, b""),
            ("./databases/", b'5', 0o771, 10123, 10123, b""),
            ("./databases/app.db", b'0', 0o660, 10123, 10123, b"SQLite format 3\0"),
            ("./shared_prefs/a.xml", b'0', 0o600, 10123, 20123, b"<map/>"),
        ]);
        let (out, f) = run(&a, &POLICY);
        assert_eq!((f.files, f.dirs, f.bytes), (2, 1, 16 + 6));
        assert_eq!(
            names(&out),
            vec![
                ("databases".into(), 0o771, 10123, 10123),
                ("databases/app.db".into(), 0o660, 10123, 10123),
                ("shared_prefs/a.xml".into(), 0o600, 10123, 20123),
            ]
        );
        assert!(f.dropped.is_empty(), "{:?}", f.dropped);
    }

    #[test]
    fn caches_the_lib_link_and_other_paths_stay_out() {
        let a = archive(&[
            ("./cache/c.bin", b'0', 0o600, 1, 1, b"x"),
            ("./code_cache/x", b'0', 0o600, 1, 1, b"x"),
            ("./lib", b'2', 0o777, 1, 1, b"/data/app/x/lib/arm64"),
            ("./lib/libfoo.so", b'0', 0o755, 1, 1, b"elf"),
            ("./cached", b'0', 0o600, 1, 1, b"a name that only starts like one"),
        ]);
        let (out, f) = run(&a, &POLICY);
        assert_eq!(names(&out).len(), 1);
        assert_eq!(f.left_out.iter().cloned().collect::<Vec<_>>(), vec!["cache", "code_cache", "lib"]);
    }

    #[test]
    fn only_the_kept_paths_are_written() {
        let a = archive(&[
            ("./files/a", b'0', 0o600, 1, 1, b"a"),
            ("./shared_prefs", b'5', 0o771, 1, 1, b""),
            ("./shared_prefs/p.xml", b'0', 0o600, 1, 1, b"p"),
        ]);
        let (out, _) = run(&a, &Policy { keep: Some(&["shared_prefs"]), ..POLICY });
        let got: Vec<String> = names(&out).into_iter().map(|n| n.0).collect();
        assert_eq!(got, vec!["shared_prefs", "shared_prefs/p.xml"]);
    }

    #[test]
    fn what_a_root_extract_must_not_see_is_dropped_and_said() {
        let a = archive(&[
            ("/etc/passwd", b'0', 0o644, 0, 0, b"root"),
            ("../escape", b'0', 0o644, 0, 0, b"x"),
            ("files/ok", b'0', 0o600, 1, 1, b"ok"),
            ("link", b'2', 0o777, 1, 1, b"../../outside"),
            ("abs", b'2', 0o777, 1, 1, b"/data/system"),
            ("good", b'2', 0o777, 1, 1, b"files/ok"),
            ("good/planted", b'0', 0o600, 1, 1, b"through the link"),
            ("hard", b'1', 0o644, 1, 1, b"files/ok"),
            ("dev", b'3', 0o644, 1, 1, b""),
            ("files/ok", b'0', 0o600, 1, 1, b"twice"),
        ]);
        let (out, f) = run(&a, &POLICY);
        let got: Vec<String> = names(&out).into_iter().map(|n| n.0).collect();
        assert_eq!(got, vec!["files/ok", "good"]);
        let said = f.dropped.join("\n");
        for why in [
            "/etc/passwd",
            "../escape",
            "link (a symlink",
            "abs (a symlink",
            "under the symlink good",
            "hard (a hard link",
            "dev (a device",
            "named twice",
        ] {
            assert!(said.contains(why), "{why} in {said}");
        }
    }

    #[test]
    fn links_inside_stay_and_those_leading_out_go() {
        assert!(link_stays_inside("a/b/l", "../x"));
        assert!(link_stays_inside("a/b/l", "../../x"));
        assert!(!link_stays_inside("a/b/l", "../../../x"));
        assert!(link_stays_inside("l", "x/y"));
        assert!(!link_stays_inside("l", ".."));
        assert!(!link_stays_inside("a/l", "x/../../.."));
        assert!(!link_stays_inside("l", "/data"));
        assert!(!link_stays_inside("l", ""));
    }

    #[test]
    fn long_names_and_pax_names_round_trip() {
        let deep = format!("files/{}/{}.txt", "d".repeat(90), "n".repeat(90));
        let a = archive(&[(&deep, b'0', 0o600, 5, 6, b"deep")]);
        let (out, f) = run(&a, &POLICY);
        assert_eq!(f.files, 1);
        assert_eq!(names(&out), vec![(deep, 0o600, 5, 6)]);
        // A pax `path` record.
        let record = "30 path=files/from-pax-header\n";
        let mut x = block(b"PaxHeader", b'x', Meta { mode: 0o644, uid: 0, gid: 0, mtime: 0 }, record.len() as u64, b"").to_vec();
        x.extend_from_slice(record.as_bytes());
        x.extend(std::iter::repeat_n(0u8, padding(record.len() as u64)));
        x.extend_from_slice(&block(b"ignored", b'0', Meta { mode: 0o600, uid: 1, gid: 1, mtime: 0 }, 1, b""));
        x.extend_from_slice(b"z");
        x.extend(std::iter::repeat_n(0u8, padding(1)));
        x.extend_from_slice(&[0u8; 2 * BLOCK]);
        let (out, _) = run(&x, &POLICY);
        assert_eq!(names(&out)[0].0, "files/from-pax-header");
    }

    #[test]
    fn damaged_archives_and_oversize_data_are_refused() {
        let a = archive(&[("files/a", b'0', 0o600, 1, 1, &[1u8; 100])]);
        let mut bad = a.clone();
        bad[0] = b'b';
        assert!(filter(bad.as_slice(), Vec::new(), &POLICY).expect_err("checksum").to_string().contains("checksum"));
        assert!(filter(&a[..BLOCK + 10], Vec::new(), &POLICY).is_err(), "cut inside the data");
        assert!(filter(a.as_slice(), Vec::new(), &Policy { max_bytes: 10, ..POLICY }).is_err(), "over the cap");
        // Nothing at all is an empty archive.
        let (out, f) = run(b"", &POLICY);
        assert_eq!((f.files, names(&out).len()), (0, 0));
    }

    #[test]
    fn many_drops_are_counted_not_listed() {
        let names: Vec<String> = (0..120).map(|i| format!("/abs{i}")).collect();
        let refs: Vec<Spec> = names.iter().map(|n| (n.as_str(), b'0', 0o600, 1, 1, &b"x"[..])).collect();
        let (_, f) = run(&archive(&refs), &POLICY);
        assert_eq!(f.dropped.len(), MAX_DROPPED + 1);
        assert_eq!(f.dropped.last().map(String::as_str), Some("and more"));
    }
}
