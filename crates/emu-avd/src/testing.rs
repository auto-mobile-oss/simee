//! Fixtures for tests here and in crates that boot AVDs (`testing` feature): disks shaped like
//! the SDK's system images, built in the test.

use std::fs::File;
use std::path::{Path, PathBuf};

use sim_core::ca_trust::SYSTEM_STORE;
use sim_core::hostfs::FileExt as _;

/// A GPT disk image of `sectors` with partitions (name, first LBA, sector count).
pub fn gpt(sectors: u64, parts: &[(&str, u64, u64)]) -> Vec<u8> {
    let mut d = vec![0u8; (sectors * 512) as usize];
    d[512..520].copy_from_slice(b"EFI PART");
    d[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes());
    d[512 + 80..512 + 84].copy_from_slice(&128u32.to_le_bytes());
    d[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
    for (i, (name, first, count)) in parts.iter().enumerate() {
        let e = 1024 + i * 128;
        d[e] = 1; // a non-zero type GUID
        d[e + 32..e + 40].copy_from_slice(&first.to_le_bytes());
        d[e + 40..e + 48].copy_from_slice(&(first + count - 1).to_le_bytes());
        for (k, c) in name.encode_utf16().enumerate() {
            d[e + 56 + k * 2..e + 58 + k * 2].copy_from_slice(&c.to_le_bytes());
        }
    }
    d
}

/// Super's metadata with `parts` (name, [(sector, sectors)]), as `lpmake` lays it out.
pub fn lp(parts: &[(&str, &[(u64, u64)])]) -> Vec<u8> {
    let mut m = vec![0u8; 4096 * 3 + 4096];
    m[4096..4100].copy_from_slice(&0x616C_4467u32.to_le_bytes());
    m[4096 + 40..4096 + 44].copy_from_slice(&4096u32.to_le_bytes());
    let h = 4096 * 3;
    m[h..h + 4].copy_from_slice(&0x414C_5030u32.to_le_bytes());
    m[h + 4..h + 6].copy_from_slice(&10u16.to_le_bytes());
    m[h + 8..h + 12].copy_from_slice(&128u32.to_le_bytes());
    let extents: usize = parts.iter().map(|p| p.1.len()).sum();
    let put = |m: &mut Vec<u8>, at: usize, v: u32| m[at..at + 4].copy_from_slice(&v.to_le_bytes());
    // Partitions at 0 (52 bytes each), extents after them (24 bytes each).
    put(&mut m, h + 80, 0);
    put(&mut m, h + 84, parts.len() as u32);
    put(&mut m, h + 88, 52);
    put(&mut m, h + 92, (parts.len() * 52) as u32);
    put(&mut m, h + 96, extents as u32);
    put(&mut m, h + 100, 24);
    let body = h + 128;
    let mut x = 0;
    for (i, (name, runs)) in parts.iter().enumerate() {
        let p = body + i * 52;
        m[p..p + name.len()].copy_from_slice(name.as_bytes());
        put(&mut m, p + 40, x as u32);
        put(&mut m, p + 44, runs.len() as u32);
        for (sector, count) in runs.iter() {
            let e = body + parts.len() * 52 + x * 24;
            m[e..e + 8].copy_from_slice(&count.to_le_bytes());
            m[e + 12..e + 20].copy_from_slice(&sector.to_le_bytes());
            x += 1;
        }
    }
    m
}

/// A GPT disk whose super holds `system` (empty) and an ext4 `vendor` with the file `path` (absolute) holding `data`.
/// Returns the image's path.
pub fn vendor_image(dir: &Path, path: &str, data: &[u8]) -> PathBuf {
    let fs_path = dir.join("vendor.fs");
    let fs = File::options().read(true).write(true).create(true).truncate(true).open(&fs_path).expect("fs");
    emu_ext4::format(&fs, emu_ext4::MIN_SIZE, "vendor", [2; 16]).expect("format");
    let mut ed = emu_ext4::edit::Editor::open(&fs, 0, emu_ext4::MIN_SIZE).expect("editor");
    let (parents, name) = path.rsplit_once('/').expect("an absolute path");
    let mut parent = String::new();
    for dir in parents.split('/').filter(|d| !d.is_empty()) {
        ed.add_dir(if parent.is_empty() { "/" } else { &parent }, dir).expect("dir");
        parent = format!("{parent}/{dir}");
    }
    ed.add_file(if parent.is_empty() { "/" } else { &parent }, name, data).expect("file");
    for (off, b) in ed.writes() {
        fs.write_all_at(&b, off).expect("apply");
    }
    let fs_bytes = std::fs::read(&fs_path).expect("fs bytes");
    let (super_lba, vendor_sector) = (2048u64, 4096u64);
    let sectors = super_lba + vendor_sector + fs_bytes.len() as u64 / 512;
    let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
    let meta = lp(&[("system", &[(2048, 8)]), ("vendor", &[(vendor_sector, fs_bytes.len() as u64 / 512)])]);
    let s = (super_lba * 512) as usize;
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let at = s + (vendor_sector * 512) as usize;
    disk[at..at + fs_bytes.len()].copy_from_slice(&fs_bytes);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    img
}

/// An SDK-shaped system image: a GPT disk with a vbmeta header (flags 0) and a super partition
/// whose `system` is an ext4 filesystem laid out system-as-root, with the store holding one
/// image CA and, when `init`, an init directory. Returns its path and the filesystem's offset.
pub fn system_img(dir: &Path, init: bool) -> (PathBuf, u64) {
    let fs_path = dir.join("fs.img");
    let fs = File::options().read(true).write(true).create(true).truncate(true).open(&fs_path).expect("fs");
    emu_ext4::format(&fs, emu_ext4::MIN_SIZE, "system", [1; 16]).expect("format");
    let mut ed = emu_ext4::edit::Editor::open(&fs, 0, emu_ext4::MIN_SIZE).expect("editor");
    for (parent, name) in [("/", "system"), ("/system", "etc"), ("/system/etc", "security"), ("/system/etc/security", "cacerts")] {
        ed.add_dir(parent, name).expect("dir");
    }
    if init {
        ed.add_dir("/system/etc", "init").expect("init");
        ed.add_file("/system/etc/init", "logd.rc", b"service logd /system/bin/logd\n").expect("rc");
    }
    ed.add_file(SYSTEM_STORE, "aaaaaaaa.0", b"-----BEGIN CERTIFICATE-----\nnot one\n").expect("image CA");
    for (off, b) in ed.writes() {
        fs.write_all_at(&b, off).expect("apply");
    }
    let fs_bytes = std::fs::read(&fs_path).expect("fs bytes");
    let (super_lba, sys_sector) = (2048u64, 2048u64);
    let sectors = super_lba + sys_sector + fs_bytes.len() as u64 / 512;
    let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
    disk[34 * 512..34 * 512 + 4].copy_from_slice(b"AVB0");
    let meta = lp(&[("system", &[(sys_sector, fs_bytes.len() as u64 / 512)])]);
    let s = (super_lba * 512) as usize;
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let at = s + (sys_sector * 512) as usize;
    disk[at..at + fs_bytes.len()].copy_from_slice(&fs_bytes);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    (img, at as u64)
}

/// [`system_img`]'s disk with an EROFS `system` (as Play Store images have it from API 34):
/// `/system/etc/init` with one script and the store with one image CA, in a partition of 1 MiB.
/// With `footer`, AVB's layout after the filesystem: a hashtree, the partition's vbmeta and the
/// footer naming them, none of which a new block may take. Returns the path, the partition's
/// offset and its length.
pub fn system_img_erofs(dir: &Path, footer: bool) -> (PathBuf, u64, u64) {
    use emu_ext4::erofs::fixture::{Node, image};
    let sys = "u:object_r:system_file:s0";
    let d = |kids: Vec<(String, Node)>| Node::Dir(sys, kids);
    let store = Node::Dir(
        sys,
        vec![(
            "aaaaaaaa.0".into(),
            Node::File("u:object_r:system_security_cacerts_file:s0", b"-----BEGIN CERTIFICATE-----\nnot one\n".to_vec()),
        )],
    );
    let init = d(vec![("logd.rc".into(), Node::File(sys, b"service logd /system/bin/logd\n".to_vec()))]);
    let etc = d(vec![("init".into(), init), ("security".into(), d(vec![("cacerts".into(), store)]))]);
    let len: u64 = 1 << 20;
    let (mut fs, used) = image(Node::Dir("u:object_r:rootfs:s0", vec![("system".into(), d(vec![("etc".into(), etc)]))]), len as usize);
    if footer {
        // A hashtree of four blocks, then a vbmeta of 1664 bytes, as avbtool lays them.
        let (tree, vbmeta) = (used, used + 4 * 4096);
        fs[tree..vbmeta].fill(0x5A);
        fs[vbmeta..vbmeta + 4].copy_from_slice(b"AVB0");
        fs[vbmeta + 4..vbmeta + 1664].fill(0x33);
        let f = len as usize - 64;
        fs[f..f + 4].copy_from_slice(b"AVBf");
        fs[f + 4..f + 8].copy_from_slice(&1u32.to_be_bytes());
        fs[f + 12..f + 20].copy_from_slice(&(used as u64).to_be_bytes());
        fs[f + 20..f + 28].copy_from_slice(&(vbmeta as u64).to_be_bytes());
        fs[f + 28..f + 36].copy_from_slice(&1664u64.to_be_bytes());
    }
    let (super_lba, sys_sector) = (2048u64, 2048u64);
    let sectors = super_lba + sys_sector + len / 512;
    let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
    disk[34 * 512..34 * 512 + 4].copy_from_slice(b"AVB0");
    let meta = lp(&[("system", &[(sys_sector, len / 512)])]);
    let s = (super_lba * 512) as usize;
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let at = s + (sys_sector * 512) as usize;
    disk[at..at + fs.len()].copy_from_slice(&fs);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    (img, at as u64, len)
}

/// A system image in `dir` (`system.img`) whose super holds an EROFS `system_dlkm` with `files`
/// in `/lib/modules`, as API 35 and later images keep their GKI modules (#2719).
pub fn system_img_dlkm(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
    use emu_ext4::erofs::fixture::{Node, image};
    let ctx = "u:object_r:system_dlkm_file:s0";
    let kids = files.iter().map(|(n, b)| ((*n).to_owned(), Node::File(ctx, b.to_vec()))).collect();
    let lib = Node::Dir(ctx, vec![("modules".into(), Node::Dir(ctx, kids))]);
    let (fs, _) = image(Node::Dir(ctx, vec![("lib".into(), lib)]), 1 << 20);
    let (super_lba, at) = (2048u64, 2048u64);
    let sectors = super_lba + at + fs.len() as u64 / 512;
    let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
    let meta = lp(&[("system_dlkm", &[(at, fs.len() as u64 / 512)])]);
    let s = (super_lba * 512) as usize;
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let o = s + (at * 512) as usize;
    disk[o..o + fs.len()].copy_from_slice(&fs);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    img
}

/// A system image in `dir` (`system.img`) whose super holds an ext4 `vendor` with `vendor` as its
/// `/build.prop`, and an EROFS `product` with `product` as its `/etc/build.prop` (#5297).
pub fn system_img_props(dir: &Path, vendor: &str, product: &str) -> PathBuf {
    use emu_ext4::erofs::fixture::{Node, image};
    let ext4 = dir.join("vendor.fs");
    let fs = File::options().read(true).write(true).create(true).truncate(true).open(&ext4).expect("fs");
    emu_ext4::format(&fs, emu_ext4::MIN_SIZE, "vendor", [2; 16]).expect("format");
    let mut ed = emu_ext4::edit::Editor::open(&fs, 0, emu_ext4::MIN_SIZE).expect("editor");
    ed.add_file("/", "build.prop", vendor.as_bytes()).expect("props");
    for (off, b) in ed.writes() {
        fs.write_all_at(&b, off).expect("apply");
    }
    let vendor = std::fs::read(&ext4).expect("fs bytes");
    std::fs::remove_file(&ext4).expect("scratch");
    let ctx = "u:object_r:system_file:s0";
    let etc = Node::Dir(ctx, vec![("build.prop".into(), Node::File(ctx, product.as_bytes().to_vec()))]);
    let (product, _) = image(Node::Dir(ctx, vec![("etc".into(), etc)]), 1 << 20);
    let (super_lba, at) = (2048u64, 2048u64);
    let (v, p) = (vendor.len() as u64 / 512, product.len() as u64 / 512);
    let mut disk = gpt(super_lba + at + v + p, &[("vbmeta", 34, 8), ("super", super_lba, at + v + p)]);
    let s = (super_lba * 512) as usize;
    let meta = lp(&[("vendor", &[(at, v)]), ("product", &[(at + v, p)])]);
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let at = s + (at * 512) as usize;
    disk[at..at + vendor.len()].copy_from_slice(&vendor);
    disk[at + vendor.len()..at + vendor.len() + product.len()].copy_from_slice(&product);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    img
}

/// [`vendor_image`] with an EROFS `vendor` of 1 MiB, as Play Store images have it, the file `compressed` or not.
pub fn vendor_image_erofs(dir: &Path, path: &str, data: &[u8], compressed: bool) -> PathBuf {
    use emu_ext4::erofs::fixture::{Node, Opts, image_with};
    let ctx = "u:object_r:vendor_configs_file:s0";
    let mut node = Node::File(ctx, data.to_vec());
    for name in path.split('/').rev().filter(|n| !n.is_empty()) {
        node = Node::Dir(ctx, vec![(name.to_owned(), node)]);
    }
    let (fs, _) = image_with(node, 1 << 20, Opts { compressed, ..Opts::default() });
    let (super_lba, at) = (2048u64, 2048u64);
    let sectors = super_lba + at + fs.len() as u64 / 512;
    let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
    let meta = lp(&[("vendor", &[(at, fs.len() as u64 / 512)])]);
    let s = (super_lba * 512) as usize;
    disk[s..s + meta.len()].copy_from_slice(&meta);
    let o = s + (at * 512) as usize;
    disk[o..o + fs.len()].copy_from_slice(&fs);
    let img = dir.join("system.img");
    std::fs::write(&img, &disk).expect("disk");
    img
}

/// A ramdisk as the SDK ships one (the legacy LZ4 frame) whose first stage loads `load`'s modules
/// with `dep`'s dependencies.
pub fn ramdisk(load: &str, dep: &str) -> Vec<u8> {
    crate::debug_boot::lz4_legacy(&sim_core::initramfs::archive(&[
        ("init", b"\x7fELF"),
        ("lib/modules/modules.load", load.as_bytes()),
        ("lib/modules/modules.dep", dep.as_bytes()),
        ("lib/modules/virtio_mmio.ko", b"mmio"),
    ]))
}

/// A call of the made-up [`waiting_init`]'s wait at `at`, followed by `jump`.
pub(crate) fn wait_call(init: &mut [u8], at: usize, jump: &[u8]) {
    use crate::init_wait::{TEST, WAIT};
    const TARGET: i32 = 0x900;
    let code = [&WAIT[..], &(TARGET - (at as i32 + 12)).to_le_bytes(), &TEST, jump].concat();
    init[at..at + code.len()].copy_from_slice(&code);
}

/// An x86_64 `/init` with the two waits of 1 s [`crate::init_wait`] looks for, and as in API 36's one of the same length that isn't
/// followed by a test of its answer.
pub fn waiting_init() -> Vec<u8> {
    use crate::init_wait::{MESSAGE, WAIT};
    let mut init = vec![0x90; 0xa00];
    init[..4].copy_from_slice(b"\x7fELF");
    init[18..20].copy_from_slice(&[62, 0]);
    init[0x80..0x80 + MESSAGE.len()].copy_from_slice(MESSAGE);
    init[0x100..0x105].copy_from_slice(&WAIT[..5]);
    wait_call(&mut init, 0x200, &[0x0f, 0x85]);
    wait_call(&mut init, 0x589, &[0x74, 0x1a]);
    init
}
