#![allow(clippy::unwrap_used)]

use super::*;
use std::io::Cursor;

/// One odc entry.
fn odc(name: &str, mode: u32, ino: u64, nlink: u64, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"070707");
    for (value, width) in [
        (1, 6),
        (ino, 6),
        (u64::from(mode), 6),
        (0, 6),
        (0, 6),
        (nlink, 6),
        (0, 6),
        (1_700_000_000, 11),
        (name.len() as u64 + 1, 6),
        (data.len() as u64, 11),
    ] {
        v.extend_from_slice(format!("{value:0width$o}").as_bytes());
    }
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    v.extend_from_slice(data);
    v
}

fn cpio(entries: &[(&str, u32, u64, u64, &[u8])]) -> Vec<u8> {
    let mut v: Vec<u8> = entries.iter().flat_map(|e| odc(e.0, e.1, e.2, e.3, e.4)).collect();
    v.extend(odc(TRAILER, 0, 0, 1, b""));
    v
}

/// A pbzx stream cutting `payload` every `step` bytes; every third chunk is stored raw.
fn pbzx(payload: &[u8], step: usize) -> Vec<u8> {
    let mut v = b"pbzx".to_vec();
    v.extend((step as u64).to_be_bytes());
    for (i, part) in payload.chunks(step).enumerate() {
        let stored = if i % 3 == 2 {
            part.to_vec()
        } else {
            let mut out = Vec::new();
            lzma_rs::xz_compress(&mut &part[..], &mut out).unwrap();
            out
        };
        v.extend((part.len() as u64).to_be_bytes());
        v.extend((stored.len() as u64).to_be_bytes());
        v.extend(stored);
    }
    v
}

/// A xar holding `members` as (name, bytes), stored as is.
fn xar(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut heap = Vec::new();
    let mut toc = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><xar><toc><checksum style=\"sha1\"><offset>0</offset><size>20</size></checksum>",
    );
    for (i, (name, bytes)) in members.iter().enumerate() {
        toc.push_str(&format!(
            "<file id=\"{}\"><name>{name}</name><type>file</type><data><offset>{}</offset><length>{}</length><size>{}</size><encoding style=\"application/octet-stream\"/></data></file>",
            i + 1,
            heap.len() + 20,
            bytes.len(),
            bytes.len()
        ));
        heap.extend_from_slice(bytes);
    }
    toc.push_str("</toc></xar>");
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(toc.as_bytes()).unwrap();
    let packed = z.finish().unwrap();
    let mut v = Vec::new();
    v.extend(XAR_MAGIC.to_be_bytes());
    v.extend(28u16.to_be_bytes());
    v.extend(1u16.to_be_bytes());
    v.extend((packed.len() as u64).to_be_bytes());
    v.extend((toc.len() as u64).to_be_bytes());
    v.extend(1u32.to_be_bytes());
    v.extend(packed);
    v.extend([0u8; 20]); // the heap's checksum slot
    v.extend(heap);
    v
}

fn xip(payload: &[u8], step: usize) -> Vec<u8> {
    xar(&[("Metadata", b"<plist/>"), ("Content", &pbzx(payload, step))])
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("simee-xip-{tag}-{}", std::process::id()));
    clear(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// Removes `dir` and what's in it. `expand` leaves read-only directories behind (the sample has
/// one), and a non-root user can't remove what's inside one until it's writable again.
fn clear(dir: &Path) {
    #[cfg(unix)]
    make_writable(dir);
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(entries) = fs::read_dir(dir) else { return };
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            make_writable(&entry.path());
        }
    }
}

fn sample() -> Vec<u8> {
    let big: Vec<u8> = (0..5000u32).flat_map(|i| i.to_le_bytes()).collect();
    cpio(&[
        (".", 0o040_755, 1, 2, b""),
        ("Xcode.app", 0o040_755, 2, 2, b""),
        ("Xcode.app/Contents", 0o040_555, 3, 2, b""),
        ("Xcode.app/Contents/Info.plist", 0o100_644, 4, 1, b"<plist>27.2</plist>"),
        ("Xcode.app/Contents/big.bin", 0o100_755, 5, 1, &big),
        ("Xcode.app/Contents/empty", 0o100_644, 6, 1, b""),
        ("Xcode.app/Contents/a", 0o100_644, 7, 2, b""),
        ("Xcode.app/Contents/b", 0o100_644, 7, 2, b"linked"),
    ])
}

#[test]
fn expands_files_across_chunk_boundaries_in_parallel() {
    let dest = scratch("ok");
    let payload = sample();
    for (threads, window, step) in [(1, 1, 61), (4, 3, 97), (8, 16, 1 << 20)] {
        clear(&dest);
        let bytes = xip(&payload, step);
        let stats = expand(&mut Cursor::new(bytes), &dest, &ExpandOptions { threads, window }).unwrap();
        let c = dest.join("Xcode.app/Contents");
        assert_eq!(fs::read_to_string(c.join("Info.plist")).unwrap(), "<plist>27.2</plist>");
        let big: Vec<u8> = (0..5000u32).flat_map(|i| i.to_le_bytes()).collect();
        assert_eq!(fs::read(c.join("big.bin")).unwrap(), big);
        assert_eq!(fs::read(c.join("empty")).unwrap(), b"");
        assert_eq!(fs::read(c.join("a")).unwrap(), b"linked");
        assert_eq!(fs::read(c.join("b")).unwrap(), b"linked");
        assert_eq!(stats.dirs, 2);
        assert_eq!(stats.files, 5);
        assert_eq!(stats.chunks, payload.len().div_ceil(step) as u64);
    }
    clear(&dest);
}

#[cfg(unix)]
#[test]
fn modes_symlinks_and_hard_links_are_kept() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dest = scratch("unix");
    let payload = cpio(&[
        ("dir", 0o040_555, 1, 2, b""),
        ("dir/run", 0o100_755, 2, 1, b"#!/bin/sh\n"),
        ("dir/a", 0o100_644, 3, 2, b"x"),
        ("dir/b", 0o100_644, 3, 2, b""),
        ("dir/link", 0o120_777, 4, 1, b"run"),
    ]);
    expand(&mut Cursor::new(xip(&payload, 50)), &dest, &ExpandOptions::default()).unwrap();
    assert_eq!(fs::metadata(dest.join("dir/run")).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::metadata(dest.join("dir")).unwrap().permissions().mode() & 0o777, 0o555);
    assert_eq!(fs::read_link(dest.join("dir/link")).unwrap(), Path::new("run"));
    assert_eq!(fs::metadata(dest.join("dir/a")).unwrap().ino(), fs::metadata(dest.join("dir/b")).unwrap().ino());
    fs::set_permissions(dest.join("dir"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(&dest).ok();
}

#[test]
fn an_entry_leaving_the_destination_is_refused() {
    for name in ["../escape", "/abs/path", "a/../../escape"] {
        let dest = scratch("trav");
        let payload = cpio(&[(name, 0o100_644, 1, 1, b"x")]);
        let err = expand(&mut Cursor::new(xip(&payload, 4096)), &dest, &ExpandOptions::default()).unwrap_err();
        assert!(matches!(err, XipError::UnsafePath(_)), "{name}: {err}");
        assert!(!dest.parent().unwrap().join("escape").exists());
        fs::remove_dir_all(&dest).ok();
    }
}

#[cfg(unix)]
#[test]
fn a_path_through_a_symlink_is_refused() {
    let dest = scratch("symlink");
    let outside = scratch("outside");
    let payload = cpio(&[("out", 0o120_777, 1, 1, outside.to_str().unwrap().as_bytes()), ("out/pwned", 0o100_644, 2, 1, b"x")]);
    let err = expand(&mut Cursor::new(xip(&payload, 4096)), &dest, &ExpandOptions::default()).unwrap_err();
    assert!(matches!(err, XipError::UnsafePath(_)), "{err}");
    assert!(!outside.join("pwned").exists());
    fs::remove_dir_all(&dest).ok();
    fs::remove_dir_all(&outside).ok();
}

fn fails(bytes: Vec<u8>) -> XipError {
    let dest = scratch("bad");
    let e = expand(&mut Cursor::new(bytes), &dest, &ExpandOptions { threads: 2, window: 2 }).unwrap_err();
    fs::remove_dir_all(&dest).ok();
    e
}

#[test]
fn damaged_archives_say_what_is_wrong() {
    assert!(matches!(fails(b"not a xar at all, just text.....".to_vec()), XipError::NotXar(_)));
    assert!(matches!(fails(xar(&[("Metadata", b"x")])), XipError::NotXar(m) if m.contains("Content")));
    assert!(matches!(fails(xar(&[("Content", b"zbxp\0\0\0\0\0\0\0\0")])), XipError::Pbzx(m) if m.contains("magic")));
    let payload = sample();
    let mut chunks = pbzx(&payload, 200);
    chunks.truncate(chunks.len() - 5);
    assert!(matches!(fails(xar(&[("Content", &chunks)])), XipError::Pbzx(_)));
    // A flipped byte inside an xz chunk fails its check, not silently.
    let mut chunks = pbzx(&payload, 200);
    let at = 12 + 16 + 20;
    chunks[at] ^= 0xff;
    assert!(matches!(fails(xar(&[("Content", &chunks)])), XipError::Pbzx(_)));
    // The cpio ends without a trailer.
    let no_trailer = odc("f", 0o100_644, 1, 1, b"data");
    assert!(matches!(fails(xip(&no_trailer, 4096)), XipError::Cpio(m) if m.contains("TRAILER")));
    // Cut inside an entry.
    assert!(matches!(fails(xip(&payload[..120], 4096)), XipError::Cpio(_)));
}

#[test]
fn a_chunk_that_decodes_to_the_wrong_size_is_refused() {
    let mut out = Vec::new();
    lzma_rs::xz_compress(&mut &b"hello"[..], &mut out).unwrap();
    let mut v = b"pbzx".to_vec();
    v.extend(0u64.to_be_bytes());
    v.extend(9u64.to_be_bytes());
    v.extend((out.len() as u64).to_be_bytes());
    v.extend(out);
    assert!(matches!(fails(xar(&[("Content", &v)])), XipError::Pbzx(m) if m.contains("decoded to 5")));
}

#[test]
fn the_table_of_contents_nests_and_unescapes() {
    let toc = "<xar><toc><file id=\"1\"><name>dir</name><file id=\"2\"><name>a&amp;b</name><data><offset>5</offset><length>7</length><size>9</size><encoding style=\"application/x-gzip\"/></data></file></file><file id=\"3\"><name>Content</name><data><offset>0</offset><length>5</length><size>5</size><encoding style=\"application/octet-stream\"/></data></file></toc></xar>";
    let files = parse_toc(toc).unwrap();
    assert_eq!(files.len(), 3);
    let f = files.iter().find(|f| f.path == "dir/a&b").unwrap();
    assert_eq!((f.offset, f.length, f.size, f.encoding.as_str()), (5, 7, 9, "application/x-gzip"));
    assert!(parse_toc("<xar><toc><file><name>x</name>").is_err());
}

#[test]
fn a_member_with_another_encoding_is_unsupported() {
    let toc = "<xar><toc><file id=\"1\"><name>Content</name><data><offset>0</offset><length>0</length><size>0</size><encoding style=\"application/x-gzip\"/></data></file></toc></xar>";
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(toc.as_bytes()).unwrap();
    let packed = z.finish().unwrap();
    let mut v = Vec::new();
    v.extend(XAR_MAGIC.to_be_bytes());
    v.extend(28u16.to_be_bytes());
    v.extend(1u16.to_be_bytes());
    v.extend((packed.len() as u64).to_be_bytes());
    v.extend((toc.len() as u64).to_be_bytes());
    v.extend(1u32.to_be_bytes());
    v.extend(packed);
    assert!(matches!(fails(v), XipError::Unsupported(_)));
}
