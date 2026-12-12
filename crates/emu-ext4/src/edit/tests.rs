use super::*;
use crate::read::Reader;
use crate::read::tests::{SIZE, add_file, image};
use std::path::{Path, PathBuf};
use std::process::Command;

fn apply(file: &File, base: u64, writes: &[(u64, Vec<u8>)]) {
    for (off, data) in writes {
        file.write_all_at(data, base + off).expect("apply");
    }
}

#[test]
fn checksums_match_their_reference_values() {
    assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283, "CRC-32C check value");
    assert_eq!(crc16(0, b"123456789"), 0xBB3D, "CRC-16/ARC check value");
}

#[test]
fn hashes_clear_the_low_bit_and_long_names_take_every_round() {
    let seed = [1, 2, 3, 4];
    for v in 0..6 {
        let h = dx_hash(b"0297e8ef.0", v, seed).expect("hash");
        assert_eq!(h & 1, 0, "version {v}");
        let long: Vec<u8> = (0..200u8).map(|i| b'a' + i % 26).collect();
        let mut other = long.clone();
        other[150] = b'Z';
        assert_ne!(dx_hash(&long, v, seed).expect("long"), dx_hash(&other, v, seed).expect("other"), "version {v}: past the first block");
    }
    // ASCII names hash alike signed and unsigned; a high byte doesn't.
    assert_eq!(dx_hash(b"abc", 1, seed).expect("s"), dx_hash(b"abc", 4, seed).expect("u"));
    assert_ne!(dx_hash(b"\xe9t\xe9", 1, seed).expect("s"), dx_hash(b"\xe9t\xe9", 4, seed).expect("u"));
    assert!(dx_hash(b"x", 6, seed).is_err());
}

/// [`add_file`]'s image with what it wrote marked used: inodes 12 and 13 and the last 13 blocks.
fn claimed(tag: &str, data: &[u8]) -> (PathBuf, File) {
    let (path, file) = image(tag);
    add_file(&file, data, false);
    let mut desc = [0u8; 32];
    file.read_exact_at(&mut desc, 4096).expect("gdt");
    let (blocks, inodes) = (u64::from(u32_at(&desc, 0)) * 4096, u64::from(u32_at(&desc, 4)) * 4096);
    let mut bitmap = vec![0u8; 4096];
    file.read_exact_at(&mut bitmap, inodes).expect("inode bitmap");
    bitmap[1] |= 0b1_1000;
    file.write_all_at(&bitmap, inodes).expect("inode bitmap");
    file.read_exact_at(&mut bitmap, blocks).expect("block bitmap");
    let last = SIZE / 4096 - 1;
    for b in last - 12..=last {
        bitmap[(b / 8) as usize] |= 1 << (b % 8);
    }
    file.write_all_at(&bitmap, blocks).expect("block bitmap");
    (path, file)
}

/// On emu-ext4's own image (no checksums, linear directories): a file added next to another reads
/// back whole once the writes are applied, and nothing else changes.
#[test]
fn an_added_file_reads_back_beside_the_one_it_copies() {
    let template = vec![7u8; 5000];
    let (path, file) = claimed("edit-plain", &template);
    let data: Vec<u8> = (0..6000u32).map(|i| (i % 251) as u8).collect();
    let mut ed = Editor::open(&file, 0, SIZE).expect("open");
    ed.add_file("/etc", "0297e8ef.0", &data).expect("add");
    ed.add_file("/etc", "simee-ca.rc", b"on early-init\n").expect("a second sees the first");
    assert_eq!(ed.read("/etc/0297e8ef.0").expect("staged read"), data, "reads see the edits");
    assert_eq!(ed.list("/etc").expect("list"), ["0297e8ef.0", "plat.cil", "simee-ca.rc"]);
    let writes = ed.writes();
    assert!(writes.iter().all(|(off, b)| off % 4096 == 0 && b.len() == 4096), "whole blocks");
    // The image itself is untouched until the writes are applied.
    assert_eq!(Reader::open(&file, 0, SIZE).expect("open").list("/etc").expect("list"), ["plat.cil"]);
    apply(&file, 0, &writes);
    let r = Reader::open(&file, 0, SIZE).expect("open");
    assert_eq!(r.read("/etc/0297e8ef.0").expect("read"), data);
    assert_eq!(r.read("/etc/simee-ca.rc").expect("read"), b"on early-init\n");
    assert_eq!(r.read("/etc/plat.cil").expect("read"), template, "the template is as it was");
    let _ = std::fs::remove_file(path);
}

/// A tree of new directories, then files in them that copy another directory's file.
#[test]
fn directories_nest_and_take_files() {
    let (path, file) = claimed("edit-dirs", b"template");
    let mut ed = Editor::open(&file, 0, SIZE).expect("open");
    ed.add_dir("/", "system").expect("system");
    ed.add_dir("/system", "etc").expect("etc");
    ed.add_file_like("/system/etc", "hosts", b"127.0.0.1 localhost\n", "/etc/plat.cil").expect("file");
    ed.add_file("/system/etc", "fstab", b"none\n").expect("its sibling is the template now");
    ed.add_file("/system", "build.prop", b"ro.x=1\n").expect("no sibling: the directory's owner");
    assert_eq!(ed.add_file_like("/system", "x", b"", "/system/etc").expect_err("a directory").kind(), ErrorKind::Unsupported);
    apply(&file, 0, &ed.writes());
    let r = Reader::open(&file, 0, SIZE).expect("open");
    assert_eq!(r.list("/system/etc").expect("list"), ["fstab", "hosts"]);
    assert_eq!(r.read("/system/etc/hosts").expect("read"), b"127.0.0.1 localhost\n");
    assert_eq!(r.list("/").expect("root"), ["etc", "lost+found", "system"]);
    assert_eq!(r.read("/system/build.prop").expect("read"), b"ro.x=1\n");
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_name_that_exists_or_a_bad_one_is_refused_with_nothing_staged() {
    let (path, file) = claimed("edit-refused", b"x");
    let mut ed = Editor::open(&file, 0, SIZE).expect("open");
    assert_eq!(ed.add_file("/etc", "plat.cil", b"y").expect_err("exists").kind(), ErrorKind::AlreadyExists);
    assert_eq!(ed.add_file("/nope", "a", b"y").expect_err("no dir").kind(), ErrorKind::NotFound);
    assert_eq!(ed.add_file("/etc", "../x", b"y").expect_err("bad name").kind(), ErrorKind::InvalidInput);
    assert!(ed.writes().is_empty());
    let _ = std::fs::remove_file(path);
}

/// A directory whose one block is full: refused, and what was staged before stays as it was.
#[test]
fn a_full_directory_is_refused_and_earlier_edits_stay() {
    let (path, file) = claimed("edit-full", b"x");
    let mut ed = Editor::open(&file, 0, SIZE).expect("open");
    ed.add_file("/etc", "first", b"1").expect("room");
    let before = ed.writes();
    let mut n = 0;
    let err = loop {
        match ed.add_file("/etc", &format!("{n:0>200}"), b"z") {
            Ok(()) => n += 1,
            Err(e) => break e,
        }
    };
    assert_eq!(err.kind(), ErrorKind::StorageFull, "{err}");
    assert!(n < 20, "a 4 KiB block holds few 200-byte names: {n}");
    assert!(ed.writes().len() >= before.len());
    assert_eq!(ed.read("/etc/first").expect("still there"), b"1");
    let _ = std::fs::remove_file(path);
}

/// Unknown or layout-changing features are refused at open.
#[test]
fn features_that_change_the_layout_are_refused() {
    let (path, file) = image("edit-features");
    let mut sb = [0u8; 1024];
    file.read_exact_at(&mut sb, SUPERBLOCK).expect("sb");
    for (at, bit, what) in
        [(0x60, INCOMPAT_META_BG, "meta_bg"), (0x60, INCOMPAT_RECOVER, "recovery"), (0x64, RO_COMPAT_BIGALLOC, "bigalloc")]
    {
        let mut s = sb;
        let v = u32_at(&s, at) | bit;
        put32(&mut s, at, v);
        file.write_all_at(&s, SUPERBLOCK).expect("sb");
        assert_eq!(Editor::open(&file, 0, SIZE).err().expect(what).kind(), ErrorKind::Unsupported, "{what}");
    }
    file.write_all_at(&sb, SUPERBLOCK).expect("sb");
    assert!(Editor::open(&file, 0, SIZE).is_ok());
    let _ = std::fs::remove_file(path);
}

/// e2fsprogs' programs, where the host has them (`/sbin`, `/usr/sbin`, Homebrew's keg, `PATH`).
fn e2fs(tool: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        ["/sbin", "/usr/sbin", "/opt/homebrew/opt/e2fsprogs/sbin", "/usr/local/opt/e2fsprogs/sbin"].iter().map(PathBuf::from).collect();
    dirs.extend(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    dirs.into_iter().map(|d| d.join(tool)).find(|p| p.is_file())
}

struct Tools {
    mke2fs: PathBuf,
    e2fsck: PathBuf,
    debugfs: PathBuf,
}

fn tools() -> Option<Tools> {
    let t = Tools { mke2fs: e2fs("mke2fs")?, e2fsck: e2fs("e2fsck")?, debugfs: e2fs("debugfs")? };
    Some(t)
}

fn run(cmd: &mut Command) -> (bool, String) {
    let out = cmd.env("E2FSPROGS_FAKE_TIME", "1700000000").output().expect("run e2fsprogs");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

const LABEL: &str = "u:object_r:system_security_cacerts_file:s0";
const RC_LABEL: &str = "u:object_r:system_file:s0";

/// An image the way Android's are made (`mke2fs -d` from a tree), with `options` (`-O`, `-b`,
/// `-I`), a cacerts directory of `certs` files and an init directory of 120 `.rc` files, every
/// one labeled; directories over a block get hashed (`e2fsck -D`, as e2fsdroid's images are).
fn fixture(t: &Tools, tag: &str, options: &[&str], certs: usize) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("emu-ext4-edit-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let tree = dir.join("tree");
    let (store, init) = (tree.join("system/etc/security/cacerts"), tree.join("system/etc/init"));
    std::fs::create_dir_all(&store).expect("tree");
    std::fs::create_dir_all(&init).expect("tree");
    let mut script = String::new();
    for i in 0..certs {
        let name = format!("{:08x}.0", (i as u32).wrapping_mul(2_654_435_761));
        std::fs::write(store.join(&name), format!("-----BEGIN CERTIFICATE-----\n{i}\n").repeat(40)).expect("cert");
        script.push_str(&format!("ea_set /system/etc/security/cacerts/{name} security.selinux {LABEL}\n"));
    }
    for i in 0..120 {
        let name = format!("android.hardware.service-number-{i}.rc");
        std::fs::write(init.join(&name), format!("service s{i} /system/bin/s{i}\n")).expect("rc");
        script.push_str(&format!("ea_set /system/etc/init/{name} security.selinux {RC_LABEL}\n"));
    }
    let img = dir.join("system.img");
    let (ok, out) = run(Command::new(&t.mke2fs).args(["-q", "-F", "-t", "ext4"]).args(options).arg("-d").arg(&tree).arg(&img).arg("16M"));
    assert!(ok, "mke2fs: {out}");
    std::fs::write(dir.join("labels"), script).expect("script");
    let (ok, out) = run(Command::new(&t.debugfs).arg("-w").arg("-f").arg(dir.join("labels")).arg(&img));
    assert!(ok && !out.contains("rror"), "debugfs: {out}");
    // Exit 1: e2fsck changed something (the indexes it built).
    let st = Command::new(&t.e2fsck).args(["-fyD"]).arg(&img).output().expect("e2fsck");
    assert!(st.status.code().is_some_and(|c| c <= 1), "e2fsck -D: {}", String::from_utf8_lossy(&st.stdout));
    img
}

/// What debugfs prints for `request` on stdout (its banner goes to stderr).
fn debugfs(t: &Tools, img: &Path, request: &str) -> String {
    let out = Command::new(&t.debugfs).arg("-R").arg(request).arg(img).output().expect("debugfs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The check: on images mke2fs made with each feature set Android's images use, the added files
/// read back with the copied label, the hashed directories still verify, and `e2fsck -fn` finds
/// nothing wrong.
#[test]
fn e2fsck_accepts_files_added_to_images_mke2fs_made() {
    let Some(t) = tools() else {
        eprintln!("SKIP: e2fsprogs (mke2fs, e2fsck, debugfs) not found; the edit is checked by the other tests only");
        return;
    };
    let configs: [(&str, &[&str], usize); 6] = [
        ("csum", &["-O", "metadata_csum,64bit,^has_journal"], 400),
        ("csum-seed", &["-O", "metadata_csum,metadata_csum_seed,^64bit"], 400),
        ("uninit", &["-O", "^metadata_csum,uninit_bg,^64bit"], 400),
        ("plain", &["-O", "^metadata_csum,^uninit_bg,^64bit"], 20),
        ("small-inodes", &["-I", "128", "-O", "^metadata_csum,^64bit"], 400),
        ("1k", &["-b", "1024", "-O", "metadata_csum"], 400),
    ];
    for (tag, options, certs) in configs {
        let img = fixture(&t, tag, options, certs);
        let htree = run(Command::new(&t.debugfs).args(["-R", "htree /system/etc/security/cacerts"]).arg(&img)).1;
        assert_eq!(certs > 100, !htree.contains("Not a hash-indexed"), "{tag}: {htree}");
        let file = File::open(&img).expect("open");
        let len = file.metadata().expect("len").len();
        let cert = format!("-----BEGIN CERTIFICATE-----\n{tag}\n-----END CERTIFICATE-----\n").into_bytes();
        let rc = b"on early-init\n    setprop a b\n".to_vec();
        let mut ed = Editor::open(&file, 0, len).expect("open");
        ed.add_file("/system/etc/security/cacerts", "0297e8ef.0", &cert).unwrap_or_else(|e| panic!("{tag}: {e}"));
        ed.add_file("/system/etc/init", "simee-ca.rc", &rc).unwrap_or_else(|e| panic!("{tag}: {e}"));
        ed.add_dir("/system/etc", "simee").unwrap_or_else(|e| panic!("{tag}: {e}"));
        ed.add_file_like("/system/etc/simee", "x", b"x", "/system/etc/init/simee-ca.rc").unwrap_or_else(|e| panic!("{tag}: {e}"));
        let writes = ed.writes();
        drop(file);
        let rw = File::options().write(true).open(&img).expect("rw");
        apply(&rw, 0, &writes);
        drop(rw);
        let fsck = Command::new(&t.e2fsck).args(["-fn"]).arg(&img).output().expect("e2fsck");
        assert!(fsck.status.success(), "{tag}: e2fsck -fn:\n{}", String::from_utf8_lossy(&fsck.stdout));
        assert_eq!(debugfs(&t, &img, "cat /system/etc/security/cacerts/0297e8ef.0").into_bytes(), cert, "{tag}");
        assert_eq!(debugfs(&t, &img, "cat /system/etc/init/simee-ca.rc").into_bytes(), rc, "{tag}");
        let label = debugfs(&t, &img, "ea_get /system/etc/security/cacerts/0297e8ef.0 security.selinux");
        assert!(label.contains(LABEL), "{tag}: {label}");
        let label = debugfs(&t, &img, "ea_get /system/etc/init/simee-ca.rc security.selinux");
        assert!(label.contains(RC_LABEL), "{tag}: {label}");
        // The kernel finds a name in a hashed directory by its hash: debugfs looks it up the same way.
        assert_eq!(debugfs(&t, &img, "cat /system/etc/simee/x"), "x", "{tag}");
        let stat = debugfs(&t, &img, "stat /system/etc/simee");
        assert!(stat.contains("Type: directory") && stat.contains("Links: 2"), "{tag}: {stat}");
        let stat = debugfs(&t, &img, "stat /system/etc/security/cacerts/0297e8ef.0");
        assert!(stat.contains("Type: regular") && stat.contains("Mode:  0644"), "{tag}: {stat}");
        let _ = std::fs::remove_dir_all(img.parent().expect("dir"));
    }
}

/// Our hash matches e2fsprogs' for every version, signed and unsigned.
#[test]
fn hashes_match_debugfs() {
    let Some(t) = tools() else {
        eprintln!("SKIP: e2fsprogs not found");
        return;
    };
    let dir = HashDir(std::env::temp_dir().join(format!("emu-ext4-hash-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).expect("dir");
    let img = dir.0.join("img");
    let (ok, out) = run(Command::new(&t.mke2fs).args(["-q", "-F", "-t", "ext4"]).arg(&img).arg("8M"));
    assert!(ok, "{out}");
    let seed = "5e8f1a2b-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
    let words: [u32; 4] = {
        let hex: String = seed.chars().filter(|c| *c != '-').collect();
        let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex")).collect();
        [0, 4, 8, 12].map(|i| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]))
    };
    for (v, name) in [(0, "legacy"), (1, "half_md4"), (2, "tea"), (3, "legacy_unsigned"), (4, "half_md4_unsigned"), (5, "tea_unsigned")] {
        for word in ["0297e8ef.0", "simee-ca.rc", "a-much-longer-file-name-that-spans-more-than-thirty-two-bytes.rc"] {
            let out = debugfs(&t, &img, &format!("dx_hash -h {name} -s {seed} {word}"));
            let Some(got) = out.split("hash of ").nth(1).and_then(|s| s.split_once(" is 0x")).map(|(_, h)| h) else {
                eprintln!("SKIP: this debugfs doesn't print dx_hash as expected: {out}");
                return;
            };
            let theirs = u32::from_str_radix(got.split_whitespace().next().expect("hash").trim_end_matches(','), 16).expect("hex");
            assert_eq!(dx_hash(word.as_bytes(), v, words).expect("hash"), theirs & !1, "{name} {word}: {out}");
        }
    }
}

/// Removes the directory of `hashes_match_debugfs` on every path: a skip or a failed assertion too (#2754).
struct HashDir(std::path::PathBuf);

impl Drop for HashDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
