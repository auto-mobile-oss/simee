use super::fixture::{Node, Opts, image_with};
use super::*;
use std::path::PathBuf;

const STORE: &str = "/system/etc/security/cacerts";
const CA_LABEL: &str = "u:object_r:system_security_cacerts_file:s0";

/// `/system/etc/{init/logd.rc, security/cacerts/<n files>}` in `size` bytes: the file, and the
/// filesystem's length.
fn fs(tag: &str, store_files: usize, size: usize) -> (PathBuf, File, u64) {
    fs_with(tag, store_files, size, Opts::default())
}

fn fs_with(tag: &str, store_files: usize, size: usize, opts: Opts) -> (PathBuf, File, u64) {
    let store: Vec<(String, Node)> =
        (0..store_files).map(|i| (format!("{i:08x}.0"), Node::File(CA_LABEL, format!("CA {i}\n").into_bytes()))).collect();
    let sys = "u:object_r:system_file:s0";
    let dir = |kids: Vec<(String, Node)>| Node::Dir(sys, kids);
    let init = dir(vec![("logd.rc".into(), Node::File(sys, b"service logd\n".to_vec()))]);
    let security = dir(vec![("cacerts".into(), dir(store))]);
    let etc = dir(vec![("init".into(), init), ("security".into(), security)]);
    let tree = Node::Dir("u:object_r:rootfs:s0", vec![("system".into(), dir(vec![("etc".into(), etc)]))]);
    let (img, used) = image_with(tree, size, opts);
    let path = std::env::temp_dir().join(format!("emu-ext4-erofs-{tag}-{}", std::process::id()));
    std::fs::write(&path, &img).expect("write");
    (path.clone(), File::open(&path).expect("open"), used as u64)
}

/// A copy of `path` with `writes` laid over it, as emu lays them over its in-memory copy.
fn applied(path: &PathBuf, writes: &[(u64, Vec<u8>)]) -> (PathBuf, File) {
    let out = path.with_extension("patched");
    std::fs::copy(path, &out).expect("copy");
    let f = File::options().read(true).write(true).open(&out).expect("open");
    for (off, b) in writes {
        f.write_all_at(b, *off).expect("apply");
    }
    (out, f)
}

fn sb_checksum_ok(f: &File) -> bool {
    let mut first = vec![0u8; 4096];
    f.read_exact_at(&mut first, 0).expect("read");
    let want = u32_at(&first, SUPERBLOCK + 4);
    first[SUPERBLOCK + 4..SUPERBLOCK + 8].fill(0);
    crc32c(!0, &first[SUPERBLOCK..]) == want
}

/// The xattr bytes of the inode at `path` (header-relative): what carries its SELinux label.
fn xattrs_of(ed: &Editor, path: &str) -> Vec<u8> {
    let i = ed.lookup(path).expect("lookup");
    ed.read_at(i.at + i.head as u64, i.xattrs).expect("xattrs")
}

#[test]
fn the_fixture_reads_back() {
    let (path, file, used) = fs("read", 3, 1 << 20);
    let ed = Editor::open(&file, 0, 1 << 20, used..(1 << 20)).expect("open");
    assert!(is_erofs(&file, 0).expect("magic"));
    assert!(sb_checksum_ok(&file));
    assert_eq!(ed.list(STORE).expect("store"), ["00000000.0", "00000001.0", "00000002.0"]);
    assert_eq!(ed.read(&format!("{STORE}/00000001.0")).expect("read"), b"CA 1\n");
    assert_eq!(ed.list("/system/etc").expect("etc"), ["init", "security"]);
    assert_eq!(ed.read("/system/etc/init/logd.rc").expect("rc"), b"service logd\n");
    assert_eq!(ed.list("/nope").expect_err("missing").kind(), ErrorKind::NotFound);
    assert!(ed.read(STORE).is_err(), "a directory isn't read as a file");
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_file_added_inline_takes_its_siblings_label_and_the_superblock_stays_valid() {
    let size = 1 << 20;
    let (path, file, used) = fs("inline", 3, size);
    let before = std::fs::read(&path).expect("read");
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    ed.add_file(STORE, "0297e8ef.0", b"-----BEGIN CERTIFICATE-----\nnew\n").expect("add");
    ed.add_file("/system/etc/init", "simee-ca.rc", b"on early-init\n").expect("add rc");
    assert_eq!(ed.list(STORE).expect("staged"), ["00000000.0", "00000001.0", "00000002.0", "0297e8ef.0"], "reads see the edits");
    let writes = ed.writes();
    assert_eq!(std::fs::read(&path).expect("read"), before, "the image is only read");
    assert!(writes.iter().all(|(off, b)| off % 4096 == 0 && b.len() == 4096), "whole blocks");
    let (out, f) = applied(&path, &writes);
    assert!(sb_checksum_ok(&f), "SB_CHKSUM computed again");
    let ed = Editor::open(&f, 0, size as u64, 0..0).expect("reopen");
    assert_eq!(ed.list(STORE).expect("store"), ["00000000.0", "00000001.0", "00000002.0", "0297e8ef.0"]);
    assert_eq!(ed.read(&format!("{STORE}/0297e8ef.0")).expect("new"), b"-----BEGIN CERTIFICATE-----\nnew\n");
    assert_eq!(ed.read("/system/etc/init/simee-ca.rc").expect("rc"), b"on early-init\n");
    assert_eq!(ed.list("/system/etc/init").expect("init"), ["logd.rc", "simee-ca.rc"]);
    assert_eq!(xattrs_of(&ed, &format!("{STORE}/0297e8ef.0")), xattrs_of(&ed, &format!("{STORE}/00000000.0")), "the CA label");
    assert_eq!(xattrs_of(&ed, "/system/etc/init/simee-ca.rc"), xattrs_of(&ed, "/system/etc/init/logd.rc"));
    let new = ed.lookup(&format!("{STORE}/0297e8ef.0")).expect("new");
    assert_eq!((new.mode, new.layout()), (S_IFREG | 0o644, LAYOUT_FLAT_INLINE));
    let mut sb = vec![0u8; 128];
    f.read_exact_at(&mut sb, SUPERBLOCK as u64).expect("sb");
    assert_eq!(u64_at(&sb, 16), 10 + 2, "two more inodes than the fixture's ten");
    assert!(u64::from(u32_at(&sb, 36)) * 4096 > used, "blocks cover the new ones");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(out));
}

/// A file replaced keeps its label and its place among the names; the ones beside it stay as they were.
#[test]
fn a_file_is_replaced_by_one_of_any_length() {
    const RC: &str = "/system/etc/init/logd.rc";
    let (path, file, _) = fs("replace", 3, 1 << 20);
    let mut ed = Editor::open(&file, 0, 1 << 20, 0..1 << 20).expect("open");
    let (names, label) = (ed.list("/system/etc/init").expect("list"), xattrs_of(&ed, RC));
    for data in [&b"on boot\n"[..], &[7u8; 9000], b""] {
        ed.replace_file(RC, data).expect("replace");
        assert_eq!(ed.read(RC).expect("read"), data);
        assert_eq!(xattrs_of(&ed, RC), label);
    }
    ed.replace_file(RC, b"the last one\n").expect("replace");
    assert_eq!(ed.replace_file("/system/etc/init", b"x").expect_err("a directory").kind(), ErrorKind::InvalidData);
    assert_eq!(ed.replace_file("/system/etc/init/none.rc", b"x").expect_err("missing").kind(), ErrorKind::NotFound);
    let (copy, patched) = applied(&path, &ed.writes());
    assert!(sb_checksum_ok(&patched));
    let ed = Editor::open(&patched, 0, 1 << 20, 0..0).expect("reopen");
    assert_eq!(ed.list("/system/etc/init").expect("list"), names);
    assert_eq!(ed.read(RC).expect("read"), b"the last one\n");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(copy));
}

#[test]
fn a_big_file_and_a_directory_of_several_blocks() {
    let size = 4 << 20;
    // 400 names of 10 bytes: about 8800 bytes of directory, three blocks.
    let (path, file, used) = fs("big", 400, size);
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    assert_eq!(ed.list(STORE).expect("store").len(), 400, "a directory with full blocks and an inline tail");
    let big: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    ed.add_file(STORE, "0000000a.1", &big).expect("big");
    ed.add_file(STORE, "ffffffff.0", b"last").expect("last");
    let (out, f) = applied(&path, &ed.writes());
    let ed = Editor::open(&f, 0, size as u64, 0..0).expect("reopen");
    let names = ed.list(STORE).expect("store");
    assert_eq!(names.len(), 402);
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "sorted across blocks, as lookup's binary search needs");
    assert_eq!(ed.read(&format!("{STORE}/0000000a.1")).expect("big"), big);
    assert_eq!(ed.lookup(&format!("{STORE}/0000000a.1")).expect("big").layout(), LAYOUT_FLAT_PLAIN);
    assert_eq!(ed.read(&format!("{STORE}/ffffffff.0")).expect("last"), b"last");
    assert_eq!(ed.read(&format!("{STORE}/0000018f.0")).expect("old"), b"CA 399\n");
    let dir = ed.lookup(STORE).expect("dir");
    assert_eq!(dir.layout(), LAYOUT_FLAT_PLAIN);
    assert!(dir.size > 8192, "{}", dir.size);
    // Every block's entries sorted, and each block's first name after the last block's last.
    let data = ed.data(&dir).expect("dir data");
    let blocks: Vec<Vec<Entry>> = data.chunks(4096).map(|b| parse_dir_block(b).expect("block")).collect();
    assert!(blocks.len() >= 3);
    for w in blocks.windows(2) {
        assert!(w[0].last().expect("last").0 < w[1][0].0);
    }
    let _ = (std::fs::remove_file(path), std::fs::remove_file(out));
}

#[test]
fn refusals() {
    let size = 1 << 20;
    let (path, file, used) = fs("refuse", 2, size);
    // No free range: nothing past the filesystem may be taken.
    let mut ed = Editor::open(&file, 0, size as u64, 0..used).expect("open");
    assert_eq!(ed.add_file(STORE, "x.0", b"x").expect_err("no room").kind(), ErrorKind::StorageFull);
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    assert_eq!(ed.add_file(STORE, "00000000.0", b"x").expect_err("exists").kind(), ErrorKind::AlreadyExists);
    for name in ["", ".", "..", "a/b"] {
        assert_eq!(ed.add_file(STORE, name, b"x").expect_err(name).kind(), ErrorKind::InvalidInput);
    }
    assert!(ed.add_file("/system/etc/init/logd.rc", "x", b"x").is_err(), "not a directory");
    assert!(ed.writes().is_empty(), "nothing staged by a refusal");
    let _ = std::fs::remove_file(&path);

    // A block in the free range that isn't zeros is never taken.
    let (path, _, used) = fs("dirty", 2, size);
    let mut img = std::fs::read(&path).expect("read");
    img[used as usize + 10] = 1;
    std::fs::write(&path, &img).expect("write");
    let file = File::open(&path).expect("open");
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    assert!(ed.add_file(STORE, "x.0", b"x").expect_err("dirty").to_string().contains("isn't free"));

    // Not EROFS, or a feature that changes the layout.
    img[SUPERBLOCK + 80..SUPERBLOCK + 84].copy_from_slice(&0x80u32.to_le_bytes());
    std::fs::write(&path, &img).expect("write");
    let file = File::open(&path).expect("open");
    assert_eq!(Editor::open(&file, 0, size as u64, 0..0).err().expect("48-bit").kind(), ErrorKind::Unsupported);
    img[SUPERBLOCK..SUPERBLOCK + 4].fill(0);
    std::fs::write(&path, &img).expect("write");
    let file = File::open(&path).expect("open");
    assert!(!is_erofs(&file, 0).expect("magic"));
    assert!(Editor::open(&file, 0, size as u64, 0..0).is_err());
    let _ = std::fs::remove_file(path);
}

#[test]
fn directory_blocks_pack_and_parse_alike() {
    let entries: Vec<Entry> = (0..500u64).map(|i| (format!("name-{i:05}").into_bytes(), i * 2, FT_REG)).collect();
    let (blocks, size) = pack_dir(&entries, 4096).expect("pack");
    assert_eq!(blocks.len() as u64, size.div_ceil(4096));
    let mut back = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        let used = if i + 1 == blocks.len() { (size - 4096 * i as u64) as usize } else { 4096 };
        back.extend(parse_dir_block(&b[..used]).expect("parse"));
    }
    assert_eq!(back, entries);
    assert!(parse_dir_block(&[0u8; 4096]).is_err(), "an empty block names no entry");
}

#[test]
fn a_directory_inode_in_block_zero_keeps_the_superblock_checksum() {
    let size = 1 << 20;
    let (path, file, used) = fs_with("block0", 2, size, Opts { meta_in_block0: true, ..Opts::default() });
    assert!(sb_checksum_ok(&file));
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    let root = ed.lookup("/").expect("root");
    assert!(root.at < 4096, "the root's inode is in block 0");
    ed.add_file("/", "new.rc", b"x\n").expect("add");
    let before = std::fs::read(&path).expect("read");
    let (out, f) = applied(&path, &ed.writes());
    assert_ne!(&before[..4096], &std::fs::read(&out).expect("read")[..4096], "block 0 changed");
    assert!(sb_checksum_ok(&f), "SB_CHKSUM covers the directory inode written into block 0");
    let ed = Editor::open(&f, 0, size as u64, 0..0).expect("reopen");
    assert_eq!(ed.list("/").expect("root"), ["new.rc", "system"]);
    assert_eq!(ed.read("/new.rc").expect("new"), b"x\n");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(out));
}

#[test]
fn a_new_file_copies_only_the_selinux_label() {
    let size = 1 << 20;
    let (path, file, used) = fs_with("caps", 2, size, Opts { capability: true, ..Opts::default() });
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    let sibling = xattrs_of(&ed, &format!("{STORE}/00000000.0"));
    assert!(sibling.windows(10).any(|w| w == b"capability"), "the sibling has a capability xattr");
    ed.add_file(STORE, "0297e8ef.0", b"new").expect("add");
    let (out, f) = applied(&path, &ed.writes());
    let ed = Editor::open(&f, 0, size as u64, 0..0).expect("reopen");
    let new = xattrs_of(&ed, &format!("{STORE}/0297e8ef.0"));
    assert!(!new.windows(10).any(|w| w == b"capability"), "no capability on the new file");
    assert_eq!(new, sibling[..new.len()], "the label, as the sibling has it");
    assert_eq!(new.len(), 12 + (4 + 7 + CA_LABEL.len() + 1).next_multiple_of(4), "header and the label only");
    assert_eq!(ed.read(&format!("{STORE}/0297e8ef.0")).expect("new"), b"new");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(out));
}

#[test]
fn multi_device_and_compressed_directory_images_are_refused() {
    let size = 1 << 20;
    let (path, _, used) = fs("multi", 2, size);
    let img = std::fs::read(&path).expect("read");
    let open = |img: &[u8]| {
        std::fs::write(&path, img).expect("write");
        let f = File::open(&path).expect("open");
        Editor::open(&f, 0, size as u64, used..size as u64).map(|_| ())
    };
    let mut feature = img.clone();
    feature[SUPERBLOCK + 80..SUPERBLOCK + 84].copy_from_slice(&0x8u32.to_le_bytes());
    open(&feature).expect("bit 0x8 with no extra devices is COMPR_HEAD2 or an empty table: accepted");
    let mut extra = img.clone();
    extra[SUPERBLOCK + 86..SUPERBLOCK + 88].copy_from_slice(&2u16.to_le_bytes());
    extra[SUPERBLOCK + 80..SUPERBLOCK + 84].copy_from_slice(&0x8u32.to_le_bytes());
    let err = open(&extra).expect_err("extra devices");
    assert_eq!(err.kind(), ErrorKind::Unsupported);
    assert!(err.to_string().contains("multi-device"), "{err}");

    // A directory stored compressed (layout 1) can't be rewritten: nothing is staged.
    std::fs::write(&path, &img).expect("write");
    let file = File::open(&path).expect("open");
    let ed = Editor::open(&file, 0, size as u64, 0..0).expect("open");
    let at = ed.lookup(STORE).expect("store").at as usize;
    let mut compressed = img.clone();
    compressed[at..at + 2].copy_from_slice(&((1u16 << 1) | (u16_at(&img, at) & 1)).to_le_bytes());
    std::fs::write(&path, &compressed).expect("write");
    let file = File::open(&path).expect("open");
    let mut ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    assert_eq!(ed.add_file(STORE, "x.0", b"x").expect_err("compressed").kind(), ErrorKind::Unsupported);
    assert!(ed.writes().is_empty());
    let _ = std::fs::remove_file(path);
}

/// An image of `blocks` 4 KiB blocks with the metadata area at block `meta`, `blocks_field`
/// blocks in its superblock, and a root directory (no entries) as a compact `FLAT_INLINE` inode
/// at the metadata area's start, with `labels` inline `security.selinux` xattr entries.
fn bare(blocks: usize, blocks_field: u32, meta: u32, labels: usize) -> Vec<u8> {
    let mut img = vec![0u8; blocks * 4096];
    let sb = &mut img[SUPERBLOCK..SUPERBLOCK + 128];
    sb[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    sb[12] = 12;
    sb[16..24].copy_from_slice(&1u64.to_le_bytes());
    sb[36..40].copy_from_slice(&blocks_field.to_le_bytes());
    sb[40..44].copy_from_slice(&meta.to_le_bytes());
    // One entry is 4 header bytes, `selinux` and a 1-byte value, padded to 12.
    let mut x = vec![0u8; 12];
    for _ in 0..labels {
        x.extend([7u8, XATTR_INDEX_SECURITY, 1, 0]);
        x.extend(b"selinux");
        x.push(0);
    }
    let icount = if labels == 0 { 0 } else { 1 + (x.len() - 12) / 4 };
    let at = meta as usize * 4096;
    img[at + 2..at + 4].copy_from_slice(&(icount as u16).to_le_bytes());
    img[at..at + 2].copy_from_slice(&(LAYOUT_FLAT_INLINE << 1).to_le_bytes());
    img[at + 4..at + 6].copy_from_slice(&(S_IFDIR | 0o755).to_le_bytes());
    img[at + 16..at + 20].copy_from_slice(&NULL_ADDR.to_le_bytes());
    if labels > 0 {
        img[at + 32..at + 32 + x.len()].copy_from_slice(&x);
    }
    img
}

fn editor_on(tag: &str, img: &[u8]) -> (PathBuf, File, u64) {
    let path = std::env::temp_dir().join(format!("emu-ext4-erofs-{tag}-{}", std::process::id()));
    std::fs::write(&path, img).expect("write");
    let file = File::open(&path).expect("open");
    (path, file, img.len() as u64)
}

#[test]
fn an_inode_number_or_offset_that_wraps_is_refused() {
    let size = 1 << 20;
    let (path, file, used) = fs("wrap", 2, size);
    let ed = Editor::open(&file, 0, size as u64, used..size as u64).expect("open");
    // A directory entry's inode number (64 bits, the image's) whose slot is the last bytes of the
    // address space: `at + 64` used to overflow.
    let nid = (u64::MAX - ed.meta) / 32;
    assert_eq!(ed.inode(nid).expect_err("past the end").kind(), ErrorKind::InvalidData);
    assert_eq!(ed.inode(u64::MAX).expect_err("past the end").kind(), ErrorKind::InvalidData);
    assert_eq!(ed.read_at(u64::MAX - 1, 4).expect_err("wraps").kind(), ErrorKind::InvalidData);
    assert_eq!(ed.read_at(size as u64 - 1, 2).expect_err("past the end").kind(), ErrorKind::InvalidData);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_metadata_area_after_the_free_blocks_takes_no_new_inode() {
    // The superblock counts 1 block and puts the metadata area at block 3: a new inode in block 1
    // has no number (its offset from the metadata area would be negative).
    let img = bare(8, 1, 3, 0);
    let (path, file, len) = editor_on("late-meta", &img);
    let mut ed = Editor::open(&file, 0, len, 0..len).expect("open");
    assert_eq!(ed.add_file("/", "x", b"x").expect_err("no number").kind(), ErrorKind::InvalidData);
    assert!(ed.writes().is_empty(), "nothing staged by a refusal");
    // The same image with the metadata area at block 1, before the free blocks, takes it.
    let (path2, file2, len2) = editor_on("early-meta", &bare(8, 2, 1, 0));
    let mut ed = Editor::open(&file2, 0, len2, 0..len2).expect("open");
    ed.add_file("/", "x", b"x").expect("add");
    assert_eq!(ed.read("/x").expect("read"), b"x");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(path2));
}

#[test]
fn a_label_that_outgrows_a_block_is_refused() {
    // 400 labels, one inline entry of 12 bytes each, 4812 bytes of xattrs: copied into a new
    // file's header they didn't fit its block, and the copy panicked.
    let img = bare(16, 8, 3, 400);
    let (path, file, len) = editor_on("big-label", &img);
    let mut ed = Editor::open(&file, 0, len, 8 * 4096..len).expect("open");
    assert_eq!(ed.add_file("/", "x", b"x").expect_err("too big").kind(), ErrorKind::InvalidData);
    assert!(ed.writes().is_empty());
    // A few labels still copy.
    let img = bare(16, 8, 3, 3);
    let (path2, file2, len2) = editor_on("small-label", &img);
    let mut ed = Editor::open(&file2, 0, len2, 8 * 4096..len2).expect("open");
    ed.add_file("/", "x", b"x").expect("add");
    assert_eq!(ed.read("/x").expect("read"), b"x");
    let _ = (std::fs::remove_file(path), std::fs::remove_file(path2));
}

#[test]
fn a_directory_name_that_would_start_at_the_end_of_a_64k_block_is_refused() {
    // Two entries fill a 64 KiB block exactly, the second's empty name starting at 65536: written
    // as a 16-bit offset it was 0, the start of the dirents.
    let entries: Vec<Entry> = vec![(vec![b'a'; 65512], 1, FT_REG), (Vec::new(), 2, FT_REG)];
    assert!(pack_dir(&entries, 65536).is_err());
    assert_eq!(pack_dir(&entries[..1], 65536).expect("one").0.len(), 1);
}

/// A byte changed where [`Editor::byte_runs`] says reads back changed, and nothing else does.
#[test]
fn a_files_bytes_are_where_they_are_said_to_be() {
    let sys = "u:object_r:system_file:s0";
    let data: Vec<u8> = (0..2 * 4096 + 100).map(|i| (i * 7 % 251) as u8).collect();
    let tree = Node::Dir(sys, vec![("big".into(), Node::File(sys, data.clone())), ("small".into(), Node::File(sys, b"abc".to_vec()))]);
    let (img, _) = image_with(tree, 1 << 20, Opts::default());
    let path = std::env::temp_dir().join(format!("emu-ext4-erofs-runs-{}", std::process::id()));
    std::fs::write(&path, &img).expect("write");
    let file = File::open(&path).expect("open");
    let ed = Editor::open(&file, 0, 1 << 20, 0..0).expect("erofs");
    // In whole blocks, across them, across the start of the inline tail, and in it.
    for (at, len, runs) in [(5, 1, 1), (4090, 12, 1), (8190, 10, 2), (8192, 100, 1), (0, data.len() as u64, 2), (8291, 1, 1)] {
        let places = ed.byte_runs("/big", at, len).expect("runs");
        assert_eq!(places.len(), runs, "{at}+{len}");
        assert_eq!(places.iter().map(|r| r.1).sum::<u64>(), len);
        let writes: Vec<_> = places.iter().map(|&(off, n)| (off, vec![0xEE; n as usize])).collect();
        let (copy, changed) = applied(&path, &writes);
        let mut want = data.clone();
        want[at as usize..(at + len) as usize].fill(0xEE);
        let after = Editor::open(&changed, 0, 1 << 20, 0..0).expect("erofs");
        assert!(after.read("/big").expect("read") == want, "{at}+{len}");
        assert_eq!(after.read("/small").expect("read"), b"abc");
        assert!(sb_checksum_ok(&changed));
        let _ = std::fs::remove_file(copy);
    }
    assert!(ed.byte_runs("/big", 8291, 2).is_err(), "past the end");
    assert!(ed.byte_runs("/", 0, 1).is_err(), "a directory");
    assert_eq!(ed.byte_runs("/none", 0, 1).expect_err("missing").kind(), ErrorKind::NotFound);
    let _ = std::fs::remove_file(path);
}

/// `/lib.so` holding `data`, compressed, in a filesystem with no free block.
fn compressed(tag: &str, data: &[u8]) -> (PathBuf, File, u64) {
    let tree = Node::Dir("u:object_r:rootfs:s0", vec![("lib.so".into(), Node::File("u:object_r:vendor_file:s0", data.to_vec()))]);
    let (img, used) = image_with(tree, 1 << 20, Opts { compressed: true, ..Opts::default() });
    let path = std::env::temp_dir().join(format!("emu-ext4-erofs-{tag}-{}", std::process::id()));
    std::fs::write(&path, &img).expect("write");
    (path.clone(), File::open(&path).expect("open"), used as u64)
}

#[test]
fn a_compressed_file_takes_a_small_edit_where_it_is() {
    let mut data: Vec<u8> = (0..5 * 4096 + 700u32).map(|i| (i / 9 % 200) as u8).collect();
    let (path, file, used) = compressed("in-place", &data);
    let mut ed = Editor::open(&file, 0, used, used..used).expect("open");
    assert_eq!(ed.read("/lib.so").expect("read"), data);
    assert_eq!(ed.byte_runs("/lib.so", 0, 1).map_err(|e| e.kind()), Err(ErrorKind::Unsupported), "it is compressed");
    // One over the border of two clusters, one in the last, and one that is there already.
    let edits = [(8190u64, vec![1, 2, 3, 4]), (data.len() as u64 - 2, vec![5, 6]), (10, data[10..14].to_vec())];
    assert!(ed.edit_in_place("/lib.so", &edits).expect("edit"));
    for (at, bytes) in &edits {
        data[*at as usize..][..bytes.len()].copy_from_slice(bytes);
    }
    assert_eq!(ed.read("/lib.so").expect("read"), data);
    // A second edit of the same cluster sees the first.
    assert!(ed.edit_in_place("/lib.so", &[(20, vec![7; 3])]).expect("again"));
    data[20..23].fill(7);
    assert!(
        ed.writes().iter().all(|(off, block)| off + block.len() as u64 <= used && *off >= 4096),
        "no new block, and not the superblock's"
    );
    let (out, patched) = applied(&path, &ed.writes());
    assert!(sb_checksum_ok(&patched));
    assert_eq!(Editor::open(&patched, 0, used, used..used).expect("open").read("/lib.so").expect("read"), data);
    let _ = (std::fs::remove_file(path), std::fs::remove_file(out));
}

#[test]
fn an_edit_that_does_not_fit_where_it_was_changes_nothing() {
    let data: Vec<u8> = (0..4 * 4096u32).map(|i| (i / 9 % 200) as u8).collect();
    let (path, file, used) = compressed("no-room", &data);
    let mut ed = Editor::open(&file, 0, used, used..used).expect("open");
    let mut x = 1u32;
    let noise: Vec<u8> = std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    })
    .take(6000)
    .collect();
    // The first cluster would take its edit, the second won't.
    assert!(!ed.edit_in_place("/lib.so", &[(5, vec![1]), (9000, noise)]).expect("no room"));
    assert!(ed.writes().is_empty());
    assert!(ed.edit_in_place("/lib.so", &[(4 * 4096 - 1, vec![0, 0])]).is_err(), "past its end");
    assert_eq!(ed.read("/lib.so").expect("read"), data);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_file_that_is_not_compressed_is_not_edited_in_place() {
    let (path, file, used) = fs("flat-in-place", 1, 1 << 20);
    let mut ed = Editor::open(&file, 0, 1 << 20, used..(1 << 20)).expect("open");
    assert!(!ed.edit_in_place("/system/etc/init/logd.rc", &[(0, b"S".to_vec())]).expect("flat"));
    assert!(ed.writes().is_empty());
    let _ = std::fs::remove_file(path);
}
