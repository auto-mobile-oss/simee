#![allow(clippy::unwrap_used)]

use super::*;
use crate::fake_xip::{cpio, odc, pbzx, xar, xar_with, xip, xz};
use std::io::Cursor;

/// Remove a tree whose directories an expansion may have made read-only.
fn rm(dir: &Path) {
    #[cfg(unix)]
    fn unseal(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let Ok(m) = fs::symlink_metadata(dir) else { return };
        if !m.is_dir() {
            return;
        }
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            unseal(&e.path());
        }
    }
    #[cfg(unix)]
    unseal(dir);
    let _ = fs::remove_dir_all(dir);
}

fn scratch(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("simee-xip-{tag}-{}-{n}", std::process::id()));
    rm(&d);
    fs::create_dir_all(&d).unwrap();
    d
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
    let payload = sample();
    for (n, (threads, window, step)) in [(1, 1, 61), (4, 3, 97), (8, 16, 1 << 20)].into_iter().enumerate() {
        let dest = scratch(&format!("ok{n}"));
        let bytes = xip(&payload, step);
        let stats = expand(&mut Cursor::new(bytes), &dest, &ExpandOptions { threads, window }, &Watch::NONE).unwrap();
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
        rm(&dest);
    }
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
    expand(&mut Cursor::new(xip(&payload, 50)), &dest, &ExpandOptions::default(), &Watch::NONE).unwrap();
    assert_eq!(fs::metadata(dest.join("dir/run")).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::metadata(dest.join("dir")).unwrap().permissions().mode() & 0o777, 0o555);
    assert_eq!(fs::read_link(dest.join("dir/link")).unwrap(), Path::new("run"));
    assert_eq!(fs::metadata(dest.join("dir/a")).unwrap().ino(), fs::metadata(dest.join("dir/b")).unwrap().ino());
    fs::set_permissions(dest.join("dir"), fs::Permissions::from_mode(0o755)).unwrap();
    rm(&dest);
}

/// What `xip --expand` does too: every kind of file, small, large, linked and read-only, keeps all but its size
/// on disk.
#[cfg(target_os = "macos")]
#[test]
fn files_are_compressed_on_disk_and_read_back_the_same() {
    use std::os::macos::fs::MetadataExt as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let dest = scratch("compress");
    let text = |len: usize| -> Vec<u8> { (0..).flat_map(|n: u32| format!("line {n}\n").into_bytes()).take(len).collect() };
    // SHA-256 in a chain: nothing makes that smaller.
    let noise = |len: usize| -> Vec<u8> {
        let mut h = [7u8; 32];
        std::iter::repeat_with(|| {
            h = Sha256::digest(h).into();
            h
        })
        .flatten()
        .take(len)
        .collect()
    };
    let small = SMALL as usize;
    let mixed = [text(small), noise(small + 5), text(2 * small)].concat();
    let files: Vec<(&str, u32, u64, Vec<u8>, bool)> = vec![
        ("block", 0o444, 1, text(4096), false),
        ("short", 0o444, 1, text(5000), true),
        ("page", 0o644, 1, text(70_000), true),
        ("whole", 0o755, 1, text(small), true),
        ("large", 0o555, 1, text(3 * small + 1), true),
        ("mixed", 0o644, 1, mixed, true),
        ("noise", 0o644, 1, noise(5000), false),
        ("film", 0o644, 1, noise(2 * small + 9), false),
        ("one", 0o644, 1, vec![1], false),
        ("empty", 0o600, 1, vec![], false),
        ("linked", 0o444, 2, text(2 * small), true),
    ];
    let filler = vec![0u8; 2 * small];
    let mut entries: Vec<(&str, u32, u64, u64, &[u8])> =
        files.iter().zip(1..).map(|((name, mode, nlink, data, _), ino)| (*name, 0o100_000 | mode, ino, *nlink, &data[..])).collect();
    entries.push(("again", 0o100_444, 11, 2, &filler));
    let payload = cpio(&entries);
    let stats = expand(&mut Cursor::new(xip(&payload, 300_001)), &dest, &ExpandOptions::default(), &Watch::NONE).unwrap();
    assert_eq!(stats.bytes, files.iter().map(|f| f.3.len() as u64).sum::<u64>());
    let can = compress::supported(&dest);
    assert_eq!(can, compress::volume_has(&dest));
    // The writer's own, so a header's time is known.
    let time = parse_odc(&payload).unwrap().mtime as i64;
    for (name, mode, nlink, data, smaller) in &files {
        let m = fs::symlink_metadata(dest.join(name)).unwrap();
        assert!(fs::read(dest.join(name)).unwrap() == *data, "{name}");
        assert_eq!((m.len(), m.permissions().mode() & 0o7777, m.nlink(), m.mtime()), (data.len() as u64, *mode, *nlink, time), "{name}");
        assert_eq!(m.st_flags() & 0x20 != 0, can && *smaller, "{name}: flags {:x}", m.st_flags());
        if can && *smaller {
            assert!(m.blocks() * 512 < (data.len() as u64).next_multiple_of(4096), "{name}: {} blocks", m.blocks());
        }
    }
    assert_eq!(fs::metadata(dest.join("again")).unwrap().ino(), fs::metadata(dest.join("linked")).unwrap().ino());
    assert_eq!(fs::read_dir(&dest).unwrap().count(), files.len() + 1, "nothing else is left there");
    rm(&dest);
}

/// A disk that fills up under a large file: the first part that can't be written ends the expansion.
#[test]
fn a_part_that_fails_stops_the_expansion_and_keeps_no_later_part() {
    let dest = scratch("part");
    let mut w = CpioWriter::new(dest.clone());
    let (part, parts) = (vec![7u8; SMALL as usize], 400);
    let head = odc("large", 0o100_644, 1, 1, &[]);
    // The same header, with the size of what follows.
    let head = [&head[..65], format!("{:011o}", SMALL * parts).as_bytes(), &head[76..]].concat();
    w.feed(&head).unwrap();
    let Phase::Data { entry: Entry { sink: Sink::Large(large, ..), .. }, .. } = &mut w.phase else { panic!("a large file") };
    // Open for reading only, and so not to be written.
    let broken = Large {
        path: large.path.clone(),
        file: File::open(&large.path).unwrap(),
        size: large.size,
        mode: large.mode,
        mtime: large.mtime,
        parts: Mutex::new(Parts { way: Way::Plain, next: 0, written: 0, waiting: BTreeMap::new() }),
    };
    *large = Arc::new(broken);
    let large = Arc::clone(large);
    let threads = w.helpers.threads.len();
    let fed = (0..parts).position(|_| w.feed(&part).is_err()).expect("the error comes while there is more to read");
    let bound = WAITING + threads + 2;
    assert!(fed <= bound, "{fed} parts were taken, {bound} at most can wait");
    assert!(w.helpers.threads.is_empty(), "no thread still writes");
    drop(w);
    assert!(large.parts.lock().unwrap().waiting.len() <= threads, "only parts that were under way");
    assert_eq!(Arc::strong_count(&large), 1, "nothing holds a part");
    rm(&dest);
}

#[test]
fn the_first_error_is_told_by_the_job_after_it_and_at_the_end() {
    let dest = scratch("first-error");
    let path = dest.join("f");
    fs::write(&path, "").unwrap();
    let job = || Job::Whole(Filling { file: File::open(&path).unwrap(), data: vec![1], mode: 0o644, mtime: 0 });
    let mut h = Helpers::new(false);
    h.fill(job()).unwrap();
    let e = (0..1000).find_map(|_| {
        std::thread::sleep(Duration::from_millis(5));
        h.fill(job()).err()
    });
    assert!(e.expect("told").raw_os_error().is_some(), "the system's own error");
    let mut h = Helpers::new(false);
    h.fill(job()).unwrap();
    assert!(h.finish().unwrap_err().raw_os_error().is_some());
    rm(&dest);
}

#[test]
fn a_fresh_expansion_checks_each_directory_once() {
    let dest = scratch("parents");
    let mut w = CpioWriter::new(dest.clone());
    let mut feed = |name: &str, mode: u32, ino: u64| {
        w.feed(&odc(name, mode, ino, 1, b"")).unwrap();
        w.checked_parent.clone()
    };
    feed("d", 0o040_755, 1);
    for (ino, name) in ["d/a", "d/b", "d/c"].into_iter().enumerate() {
        assert_eq!(feed(name, 0o100_644, ino as u64 + 2), Some(dest.join("d")), "{name} leaves its parent verified");
    }
    rm(&dest);
}

#[test]
fn small_and_large_files_all_arrive() {
    let dest = scratch("helpers");
    let large = vec![7u8; SMALL as usize + 1];
    let mut payload = odc("d", 0o040_755, 1, 2, b"");
    for i in 0..200u64 {
        payload.extend(odc(&format!("d/{i}"), 0o100_644, i + 2, 1, format!("file {i}").as_bytes()));
    }
    payload.extend(odc("d/large", 0o100_644, 900, 1, &large));
    payload.extend(odc(TRAILER, 0, 0, 1, b""));
    let mut w = CpioWriter::new(dest.clone());
    payload.chunks(1000).for_each(|c| w.feed(c).unwrap());
    let stats = w.finish().unwrap();
    assert_eq!(stats.files, 201);
    for i in 0..200 {
        assert_eq!(fs::read_to_string(dest.join(format!("d/{i}"))).unwrap(), format!("file {i}"));
    }
    assert!(fs::read(dest.join("d/large")).unwrap() == large);
    rm(&dest);
}

/// Times writing a tree of Xcode's shape (11,000 directories, 126,000 files) from a decoded archive:
/// `cargo test --release -p simee-apple-tooling expand_costs -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: writes 126,000 files"]
fn expand_costs() {
    let dest = scratch("costs");
    let mut payload = Vec::new();
    let mut ino = 0;
    for d in 0..11_000 {
        let dir = format!("Xcode.app/Contents/Developer/g{}/d{d}", d / 100);
        payload.extend(odc(&dir, 0o040_755, ino, 2, b""));
        for f in 0..126 / 11 {
            ino += 1;
            payload.extend(odc(&format!("{dir}/file{f}"), 0o100_644, ino & 0o777_777, 1, &[7; 4096]));
        }
    }
    payload.extend(odc(TRAILER, 0, 0, 1, b""));
    let mut w = CpioWriter::new(dest.clone());
    let start = std::time::Instant::now();
    payload.chunks(16 << 20).for_each(|c| w.feed(c).unwrap());
    let stats = w.finish().unwrap();
    println!("{} files, {} directories in {:.2?}", stats.files, stats.dirs, start.elapsed());
    rm(&dest);
}

#[test]
fn an_entry_leaving_the_destination_is_refused() {
    for name in ["../escape", "/abs/path", "a/../../escape"] {
        let dest = scratch("trav");
        let payload = cpio(&[(name, 0o100_644, 1, 1, b"x")]);
        let err = expand(&mut Cursor::new(xip(&payload, 4096)), &dest, &ExpandOptions::default(), &Watch::NONE).unwrap_err();
        assert!(matches!(err, XipError::UnsafePath(_)), "{name}: {err}");
        assert!(!dest.parent().unwrap().join("escape").exists());
        rm(&dest);
    }
}

#[cfg(unix)]
#[test]
fn a_path_through_a_symlink_is_refused() {
    let dest = scratch("symlink");
    let outside = scratch("outside");
    let payload = cpio(&[("out", 0o120_777, 1, 1, outside.to_str().unwrap().as_bytes()), ("out/pwned", 0o100_644, 2, 1, b"x")]);
    let err = expand(&mut Cursor::new(xip(&payload, 4096)), &dest, &ExpandOptions::default(), &Watch::NONE).unwrap_err();
    assert!(matches!(err, XipError::UnsafePath(_)), "{err}");
    assert!(!outside.join("pwned").exists());
    rm(&dest);
    rm(&outside);
}

fn fails(bytes: Vec<u8>) -> XipError {
    let dest = scratch("bad");
    let e = expand(&mut Cursor::new(bytes), &dest, &ExpandOptions { threads: 2, window: 2 }, &Watch::NONE).unwrap_err();
    rm(&dest);
    e
}

#[test]
fn damaged_archives_say_what_is_wrong() {
    assert!(matches!(fails(b"not a xar at all, just text.....".to_vec()), XipError::NotXar(_)));
    assert!(matches!(fails(xar(&[("Metadata", b"x")])), XipError::NotXar(m) if m.contains("Content")));
    assert!(matches!(fails(xar(&[("Content", b"zbxp\0\0\0\0\0\0\0\0")])), XipError::Unsupported(m) if m.contains("magic")));
    let payload = sample();
    let mut chunks = pbzx(&payload, 200);
    chunks.truncate(chunks.len() - 5);
    let e = fails(xar(&[("Content", &chunks)]));
    assert!(matches!(e, XipError::Pbzx(_)), "{e}");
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

/// As in the `.xip` of Xcode 27.2: 5,947 files there have several names, and only the first has the bytes.
#[cfg(unix)]
#[test]
fn the_filler_under_later_names_of_a_file_never_reaches_it() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let real = b"the real bytes of a file";
    let mut filler = b"NULLcanary".to_vec();
    filler.resize(real.len(), 0);
    let dir = sim_core::scratch::Scratch::new("simee-xip-links");
    let expanded = |to: &str, first: &[u8], later: &[u8]| {
        let file = |name: &'static str, bytes| (name, 0o100_444, 7, 3, bytes);
        let archive = xip(&cpio(&[file("a", first), file("b", later), file("c", &filler)]), 4096);
        expand(&mut Cursor::new(archive), &dir.join(to), &ExpandOptions::default(), &Watch::NONE).unwrap();
        let meta = |name: &str| fs::metadata(dir.join(to).join(name)).unwrap();
        for name in ["a", "b", "c"] {
            assert_eq!(fs::read(dir.join(to).join(name)).unwrap(), real, "{to}: {name}");
            assert_eq!((meta(name).ino(), meta(name).nlink(), meta(name).permissions().mode() & 0o777), (meta("a").ino(), 3, 0o444));
        }
    };
    expanded("first", real, &filler);
    // A read-only file whose bytes come under a later name is opened again.
    expanded("second", b"", real);
}

/// The archive of Xcode 27.2 names no path twice, whatever the case.
#[test]
fn a_path_that_comes_twice_is_refused_whatever_its_case() {
    let file = |name: &'static str, ino| (name, 0o100_644, ino, 1, &b"x"[..]);
    let dir = |name: &'static str, ino| (name, 0o040_755, ino, 2, &b""[..]);
    for (first, second) in [
        (file("a", 1), file("a", 2)),
        (file("a", 1), file("./a", 2)),
        (file("Read", 1), file("read", 2)),
        (dir("d", 1), dir("D", 2)),
        (file("a", 1), ("A", 0o120_777, 2, 1, &b"b"[..])),
    ] {
        let e = fails(xip(&cpio(&[first, second]), 4096));
        assert!(matches!(&e, XipError::Cpio(m) if m.contains("twice")), "{} {}: {e}", first.0, second.0);
    }
}

#[cfg(unix)]
#[test]
fn a_later_name_of_a_file_has_its_size_and_only_filler() {
    let bytes = b"0123456789abcdef".as_slice();
    let mut filler = b"NULLcanary".to_vec();
    filler.resize(bytes.len(), 0);
    let expanded = |later: &[u8], chunk| {
        let dir = sim_core::scratch::Scratch::new("simee-xip-filler");
        let archive = xip(&cpio(&[("a", 0o100_644, 7, 2, bytes), ("b", 0o100_644, 7, 2, later)]), chunk);
        expand(&mut Cursor::new(archive), &dir.join("out"), &ExpandOptions::default(), &Watch::NONE).map(drop)
    };
    // Whole, and cut into pieces inside the mark.
    for chunk in [4096, 7] {
        expanded(&filler, chunk).unwrap();
        expanded(&[0; 16], chunk).unwrap();
        let mut end = filler.clone();
        end[15] = 1;
        for (other, why) in [(bytes, "bytes of its own"), (&end, "bytes of its own"), (&filler[..15], "another size")] {
            let e = expanded(other, chunk).unwrap_err();
            assert!(matches!(&e, XipError::Unsupported(m) if m.contains(why)), "{e}");
        }
    }
}

#[test]
fn a_symlink_target_longer_than_a_path_is_refused() {
    let link = |n: usize| xip(&cpio(&[("l", 0o120_777, 1, 1, &vec![b'a'; n])]), 4096);
    assert!(matches!(fails(link(4097)), XipError::Cpio(m) if m.contains("4097 bytes")));
}

#[test]
fn a_chunk_that_decodes_to_the_wrong_size_is_refused() {
    let out = xz(b"hello");
    let mut v = b"pbzx".to_vec();
    v.extend(0u64.to_be_bytes());
    v.extend(9u64.to_be_bytes());
    v.extend((out.len() as u64).to_be_bytes());
    v.extend(&out);
    assert!(matches!(fails(xar(&[("Content", &v)])), XipError::Pbzx(m) if m.contains("decoded to 5")));
    // A dictionary larger than any chunk is refused before it is allocated: byte 14 is the LZMA2
    // filter's, 40 means 4 GiB, and the block header's CRC-32 follows it.
    let mut huge = out;
    assert_eq!(&huge[12..16], [2, 0, 0x21, 1], "a block header of 12 bytes with the LZMA2 filter alone");
    huge[16] = 40;
    let crc = crc32fast::hash(&huge[12..20]);
    huge[20..24].copy_from_slice(&crc.to_le_bytes());
    let e = decode_chunk(Chunk { size: 1000, stored: huge }).unwrap_err().to_string();
    assert!(e.contains("memory"), "{e}");
}

#[test]
fn the_table_of_contents_nests_and_unescapes() {
    let toc = "<xar><toc><file id=\"1\"><name>dir</name><file id=\"2\"><name>a&amp;b</name><data><offset>5</offset><length>7</length><size>9</size><encoding style=\"application/x-gzip\"/></data></file></file><file id=\"3\"><name>Content</name><data><offset>0</offset><length>5</length><size>5</size><encoding style=\"application/octet-stream\"/></data></file></toc></xar>";
    let (files, checksum) = parse_toc(toc).unwrap();
    assert_eq!(checksum, None);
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

/// Expand; whether it refuses or writes `b` as a fresh file, nothing outside may change.
#[cfg(unix)]
fn stays_inside(payload: &[u8], outside: &Path, dest: &Path) {
    if let Err(e) = expand(&mut Cursor::new(xip(payload, 64)), dest, &ExpandOptions::default(), &Watch::NONE) {
        assert!(matches!(&e, XipError::UnsafePath(_)) || e.to_string().contains("twice"), "{e}");
    }
    assert_eq!(fs::read_to_string(outside.join("victim")).unwrap(), "safe");
}

#[cfg(unix)]
#[test]
fn a_hard_link_cannot_be_aimed_outside_through_a_replaced_name() {
    use std::os::unix::fs::PermissionsExt;
    // The first name becomes a symlink to a file outside, then a second name links to it.
    let (dest, outside) = (scratch("hl1"), scratch("hl1-out"));
    fs::write(outside.join("victim"), "safe").unwrap();
    let target = outside.join("victim");
    let payload =
        cpio(&[("a", 0o100_644, 7, 2, b""), ("a", 0o120_777, 8, 1, target.to_str().unwrap().as_bytes()), ("b", 0o100_644, 7, 2, b"PWNED")]);
    stays_inside(&payload, &outside, &dest);
    rm(&dest);
    // The first name's directory becomes a symlink to a directory outside holding the same name.
    let dest = scratch("hl2");
    fs::write(outside.join("a"), "safe").unwrap();
    fs::write(outside.join("victim"), "safe").unwrap();
    let payload = cpio(&[
        ("d", 0o040_755, 1, 2, b""),
        ("d/a", 0o100_644, 7, 2, b""),
        ("d", 0o120_777, 8, 1, outside.to_str().unwrap().as_bytes()),
        ("b", 0o100_644, 7, 2, b"PWNED"),
    ]);
    stays_inside(&payload, &outside, &dest);
    assert_eq!(fs::read_to_string(outside.join("a")).unwrap(), "safe");
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    rm(&dest);
    rm(&outside);
}

#[cfg(unix)]
#[test]
fn a_deferred_directory_mode_does_not_follow_a_replacing_symlink() {
    use std::os::unix::fs::PermissionsExt;
    let (dest, outside) = (scratch("mode"), scratch("mode-out"));
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    let payload = cpio(&[("d", 0o040_777, 1, 2, b""), ("d", 0o120_777, 2, 1, outside.to_str().unwrap().as_bytes())]);
    let e = expand(&mut Cursor::new(xip(&payload, 4096)), &dest, &ExpandOptions::default(), &Watch::NONE).unwrap_err();
    assert!(e.to_string().contains("twice"), "{e}");
    assert_eq!(fs::metadata(&outside).unwrap().permissions().mode() & 0o777, 0o700);
    rm(&dest);
    rm(&outside);
}

#[test]
fn a_chunk_that_expands_past_its_declared_size_is_stopped() {
    let out = xz(&vec![0u8; 1 << 20]);
    let mut v = b"pbzx".to_vec();
    v.extend(0u64.to_be_bytes());
    v.extend(100u64.to_be_bytes());
    v.extend((out.len() as u64).to_be_bytes());
    v.extend(out);
    assert!(matches!(fails(xar(&[("Content", &v)])), XipError::Pbzx(m) if m.contains("past its declared size")));
}

#[test]
fn a_chunk_larger_than_the_stream_or_the_cap_is_refused() {
    let mut v = b"pbzx".to_vec();
    v.extend(0u64.to_be_bytes());
    v.extend(10u64.to_be_bytes());
    v.extend((1u64 << 40).to_be_bytes());
    assert!(matches!(fails(xar(&[("Content", &v)])), XipError::Pbzx(_)));
    let mut v = b"pbzx".to_vec();
    v.extend(0u64.to_be_bytes());
    v.extend(10u64.to_be_bytes());
    v.extend(1000u64.to_be_bytes());
    v.extend([0u8; 10]);
    assert!(matches!(fails(xar(&[("Content", &v)])), XipError::Pbzx(_)));
}

#[test]
fn offsets_that_overflow_are_not_xar() {
    let toc = format!(
        "<xar><toc><file id=\"1\"><name>Content</name><data><offset>{}</offset><length>1</length><size>1</size></data></file></toc></xar>",
        u64::MAX
    );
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
    assert!(matches!(fails(v), XipError::NotXar(m) if m.contains("out of range")));
}

fn checks(bytes: &[u8]) -> Result<Checked, XipError> {
    check(&mut Cursor::new(bytes), &Watch::NONE)
}

/// Where `needle` starts in `bytes`.
fn find(bytes: &[u8], needle: &[u8]) -> usize {
    bytes.windows(needle.len()).position(|w| w == needle).unwrap()
}

#[test]
fn an_intact_archive_has_its_checksums_and_says_its_expanded_size() {
    let payload = sample();
    let bytes = xip(&payload, 997);
    let told = std::cell::Cell::new(0);
    let watch = Watch { canceled: &|| false, progress: &|n| told.set(n) };
    let got = check(&mut Cursor::new(&bytes), &watch).unwrap();
    assert_eq!((got.expanded, got.chunks), (payload.len() as u64, payload.len().div_ceil(997) as u64));
    assert_eq!(told.get(), got.content);
}

#[test]
fn a_changed_byte_anywhere_in_the_table_or_the_content_is_refused() {
    let payload = sample();
    let good = xip(&payload, 997);
    let content = find(&good, b"pbzx");
    // The stream's first byte, one in a chunk, one in the raw third chunk's neighborhood, the last.
    for at in [content, content + 40, (content + good.len()) / 2, good.len() - 1] {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        let e = checks(&bytes).unwrap_err();
        assert!(matches!(&e, XipError::Checksum(m) if m.contains("`Content`")), "byte {at}: {e}");
    }
    // The table's stored checksum, right before the first member.
    let mut bytes = good.clone();
    let slot = find(&good, b"<plist/>") - 20;
    bytes[slot] ^= 1;
    assert!(matches!(checks(&bytes), Err(XipError::Checksum(m)) if m.contains("table of contents")));
    // `Content` replaced as a whole by another valid stream of the same length, its table untouched.
    let raw = |byte: u8| {
        let data = [byte; 64];
        let mut v = b"pbzx".to_vec();
        v.extend(64u64.to_be_bytes());
        v.extend(64u64.to_be_bytes());
        v.extend(64u64.to_be_bytes());
        v.extend(data);
        v
    };
    let mut bytes = xar(&[("Content", &raw(1))]);
    let at = find(&bytes, b"pbzx");
    bytes.splice(at.., raw(2));
    assert!(matches!(checks(&bytes), Err(XipError::Checksum(_))));
}

#[test]
fn a_rewritten_table_is_refused_by_the_checksum_the_signature_covers() {
    // The same archive with another `Content` and a table that names its checksum, but the first one's slot.
    let (a, b) = (xip(&sample(), 997), xip(&cpio(&[("evil", 0o100_644, 1, 1, b"x")]), 997));
    let slot = |v: &[u8]| find(v, b"<plist/>") - 20;
    let mut forged = b.clone();
    forged[slot(&b)..slot(&b) + 20].copy_from_slice(&a[slot(&a)..slot(&a) + 20]);
    assert!(checks(&b).is_ok());
    assert!(matches!(checks(&forged), Err(XipError::Checksum(m)) if m.contains("table of contents")));
}

#[test]
fn an_archive_that_states_no_checksum_is_refused_and_an_unknown_style_is_unsupported() {
    let content = pbzx(&sample(), 997);
    let with = |edit: fn(String) -> String| checks(&xar_with(&[("Content", &content)], edit)).unwrap_err();
    let cut = |toc: String, from: &str, to: &str| {
        let (a, b) = (toc.find(from).unwrap(), toc.find(to).unwrap() + to.len());
        format!("{}{}", &toc[..a], &toc[b..])
    };
    let e = checks(&xar_with(&[("Content", &content)], |t| cut(t, "<checksum", "</checksum>"))).unwrap_err();
    assert!(matches!(&e, XipError::Checksum(m) if m.contains("for itself")), "{e}");
    let e = checks(&xar_with(&[("Content", &content)], |t| cut(t, "<archived-checksum", "</archived-checksum>"))).unwrap_err();
    assert!(matches!(&e, XipError::Checksum(m) if m.contains("`Content`")), "{e}");
    let e = with(|t| t.replace("<size>20</size>", "<size>4</size>"));
    assert!(matches!(&e, XipError::Checksum(_)), "{e}");
    let e = with(|t| t.replace("<checksum style=\"sha1\">", "<checksum style=\"md5\">"));
    assert!(matches!(&e, XipError::Unsupported(m) if m.contains("md5")), "{e}");
    let e = with(|t| t.replace("<archived-checksum style=\"sha1\">", "<archived-checksum style=\"crc\">"));
    assert!(matches!(&e, XipError::Unsupported(m) if m.contains("crc")), "{e}");
}

#[test]
fn a_payload_of_another_format_is_unsupported_not_damaged() {
    let mut newc = b"070701".to_vec();
    newc.resize(200, b'0');
    assert!(matches!(fails(xip(&newc, 4096)), XipError::Unsupported(m) if m.contains("odc")));
    // Later on it is damage: the archive was one.
    let mut bad = odc("f", 0o100_644, 1, 1, b"data");
    bad.extend(newc);
    assert!(matches!(fails(xip(&bad, 4096)), XipError::Cpio(_)));
}

#[test]
fn a_canceled_check_and_expansion_stop_and_end_every_thread() {
    let payload = sample();
    let bytes = xip(&payload, 97);
    let stop = Watch { canceled: &|| true, progress: &|_| {} };
    assert!(matches!(check(&mut Cursor::new(&bytes), &stop), Err(XipError::Canceled)));
    // Canceled once a part was written.
    let dest = scratch("cancel");
    let written = std::cell::Cell::new(0);
    let watch = Watch { canceled: &|| written.get() > 500, progress: &|n| written.set(n) };
    let e = expand(&mut Cursor::new(bytes), &dest, &ExpandOptions { threads: 3, window: 4 }, &watch).unwrap_err();
    assert!(matches!(e, XipError::Canceled), "{e}");
    assert!(written.get() < payload.len() as u64);
    rm(&dest);
}
