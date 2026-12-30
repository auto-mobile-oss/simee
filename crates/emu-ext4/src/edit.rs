//! Adding a file to an existing ext4 filesystem without writing it: the edit is a set of whole
//! blocks ([`Editor::writes`]) the caller lays over the image, as emu lays a CA over its in-memory
//! copy of a guest's read-only system partition (#713). The image file is only read.
//!
//! [`Editor::add_dir`] makes an empty directory the same way (its owner and label its parent's).
//!
//! What is supported is what Android's system images are: 1–64 KiB blocks, 32- or 64-bit group
//! descriptors, `flex_bg`, extents, linear and hashed (`dir_index`, up to `largedir`'s three levels) directories,
//! `metadata_csum` (with or without `csum_seed`) or `uninit_bg` checksums, and extended
//! attributes in the inode or in a shared block. A new file takes one free inode and one run of
//! free blocks, its owner, mode, flags and extended attributes (the SELinux label) copied from a
//! regular file already in the directory (or the directory's own, mode 0644), and one entry in a directory block with room for it.
//! Nothing grows: a directory, or a hashed directory's leaf, with no room, or a filesystem with no
//! free inode or run of blocks, is an error saying so. So are features that change the layout or
//! the meaning of blocks (`meta_bg`, `bigalloc`, `inline_data` in the template, a journal that
//! needs recovery, `dirdata`, encryption, casefolding).
//!
//! Backup superblocks and group descriptors keep the old free counts, as the kernel's own
//! allocations leave them; `e2fsck -fn` accepts the result.

use crate::hostfs::FileExt;
use emu_blockmath::{Bit, FreeRun, GroupSpan, LeafRun, bit, free_run, group_span, leaf_run};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Error, ErrorKind};

const SUPERBLOCK: u64 = 1024;
const EXTENT_MAGIC: u16 = 0xF30A;
const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const ROOT_INO: u32 = 2;

const COMPAT_DIR_INDEX: u32 = 0x20;
const INCOMPAT_FILETYPE: u32 = 0x2;
const INCOMPAT_RECOVER: u32 = 0x4;
const INCOMPAT_META_BG: u32 = 0x10;
const INCOMPAT_EXTENTS: u32 = 0x40;
const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_DIRDATA: u32 = 0x1000;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const INCOMPAT_ENCRYPT: u32 = 0x10000;
const INCOMPAT_CASEFOLD: u32 = 0x20000;
/// Incompatible features this edits through: what changes neither layout nor block meaning.
const INCOMPAT_KNOWN: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | 0x200 // flex_bg
    | 0x8000 // inline_data (only refused in the files it touches)
    | 0x4000 // largedir
    | 0x400 // ea_inode: big values elsewhere; small ones (a label) are where they always were
    | INCOMPAT_CSUM_SEED
    | 0x100; // mmp
const RO_COMPAT_GDT_CSUM: u32 = 0x10;
const RO_COMPAT_BIGALLOC: u32 = 0x200;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

const INDEX_FL: u32 = 0x1000;
const HUGE_FILE_FL: u32 = 0x40000;
const EXTENTS_FL: u32 = 0x80000;
const INLINE_DATA_FL: u32 = 0x1000_0000;
const BG_INODE_UNINIT: u16 = 0x1;
const BG_BLOCK_UNINIT: u16 = 0x2;
const XATTR_MAGIC: u32 = 0xEA02_0000;
const MAX_DEPTH: u16 = 5;
const MAX_FILE: u64 = 64 << 20;

fn bad(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, what.into())
}

fn full(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::StorageFull, what.into())
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, what.into())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// CRC-32C (Castagnoli) as the kernel's `crc32c_le` runs it: no inversion in or out.
pub fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    crc
}

/// CRC-16 (ANSI, reflected 0xA001), as `uninit_bg`'s group descriptor checksums use it.
fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

/// The hash a hashed directory files `name` under (fs/ext4/hash.c): `version` is the index's
/// (0 legacy, 1 half MD4, 2 TEA; 3–5 the same with unsigned characters), `seed` the
/// superblock's `s_hash_seed`. The low bit is cleared, as the index keeps it for collisions.
pub fn dx_hash(name: &[u8], version: u8, seed: [u32; 4]) -> io::Result<u32> {
    let unsigned = version >= 3;
    let mut buf = if seed.iter().any(|&s| s != 0) { seed } else { [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476] };
    let hash = match version % 3 {
        0 => {
            let (mut h0, mut h1) = (0x12A3_FE2Du32, 0x37AB_E8F9u32);
            for &c in name {
                let c = if unsigned { u32::from(c) } else { i32::from(c as i8) as u32 };
                let mut h = h1.wrapping_add(h0 ^ c.wrapping_mul(7_152_373));
                if h & 0x8000_0000 != 0 {
                    h = h.wrapping_sub(0x7FFF_FFFF);
                }
                h1 = h0;
                h0 = h;
            }
            h0 << 1
        }
        1 => {
            let mut p = name;
            loop {
                let words = str2hashbuf(p, unsigned, 8);
                half_md4(&mut buf, &words);
                if p.len() <= 32 {
                    break;
                }
                p = &p[32..];
            }
            buf[1]
        }
        _ => {
            let mut p = name;
            loop {
                let words = str2hashbuf(p, unsigned, 4);
                tea(&mut buf, &words);
                if p.len() <= 16 {
                    break;
                }
                p = &p[16..];
            }
            buf[0]
        }
    };
    if version > 5 {
        return Err(unsupported(format!("directory hash version {version}")));
    }
    let hash = hash & !1;
    Ok(if hash == 0x7FFF_FFFF << 1 { (0x7FFF_FFFF - 1) << 1 } else { hash })
}

/// `str2hashbuf_{signed,unsigned}`: up to `num` words of `msg`, padded with its length.
fn str2hashbuf(msg: &[u8], unsigned: bool, num: usize) -> [u32; 8] {
    let len = msg.len() as u32;
    let mut pad = len | (len << 8);
    pad |= pad << 16;
    let mut out = [pad; 8];
    let mut val = pad;
    let (mut i_out, mut left) = (0, num);
    for (i, &c) in msg.iter().take(num * 4).enumerate() {
        let c = if unsigned { u32::from(c) } else { i32::from(c as i8) as u32 };
        val = c.wrapping_add(val << 8);
        if i % 4 == 3 {
            out[i_out] = val;
            i_out += 1;
            val = pad;
            left -= 1;
        }
    }
    if left > 0 {
        out[i_out] = val;
    }
    out
}

fn half_md4(buf: &mut [u32; 4], x: &[u32; 8]) {
    let f = |x: u32, y: u32, z: u32| z ^ (x & (y ^ z));
    let g = |x: u32, y: u32, z: u32| (x & y).wrapping_add((x ^ y) & z);
    let h = |x: u32, y: u32, z: u32| x ^ y ^ z;
    let (k2, k3) = (0o13240474631u32, 0o15666365641u32);
    let [mut a, mut b, mut c, mut d] = *buf;
    let r = |fun: &dyn Fn(u32, u32, u32) -> u32, a: u32, b: u32, c: u32, d: u32, x: u32, s: u32| {
        a.wrapping_add(fun(b, c, d)).wrapping_add(x).rotate_left(s)
    };
    // Round 1.
    for (n, &(i, s)) in [(0, 3), (1, 7), (2, 11), (3, 19), (4, 3), (5, 7), (6, 11), (7, 19)].iter().enumerate() {
        match n % 4 {
            0 => a = r(&f, a, b, c, d, x[i], s),
            1 => d = r(&f, d, a, b, c, x[i], s),
            2 => c = r(&f, c, d, a, b, x[i], s),
            _ => b = r(&f, b, c, d, a, x[i], s),
        }
    }
    // Round 2.
    for (n, &(i, s)) in [(1, 3), (3, 5), (5, 9), (7, 13), (0, 3), (2, 5), (4, 9), (6, 13)].iter().enumerate() {
        let x = x[i].wrapping_add(k2);
        match n % 4 {
            0 => a = r(&g, a, b, c, d, x, s),
            1 => d = r(&g, d, a, b, c, x, s),
            2 => c = r(&g, c, d, a, b, x, s),
            _ => b = r(&g, b, c, d, a, x, s),
        }
    }
    // Round 3.
    for (n, &(i, s)) in [(3, 3), (7, 9), (2, 11), (6, 15), (1, 3), (5, 9), (0, 11), (4, 15)].iter().enumerate() {
        let x = x[i].wrapping_add(k3);
        match n % 4 {
            0 => a = r(&h, a, b, c, d, x, s),
            1 => d = r(&h, d, a, b, c, x, s),
            2 => c = r(&h, c, d, a, b, x, s),
            _ => b = r(&h, b, c, d, a, x, s),
        }
    }
    buf[0] = buf[0].wrapping_add(a);
    buf[1] = buf[1].wrapping_add(b);
    buf[2] = buf[2].wrapping_add(c);
    buf[3] = buf[3].wrapping_add(d);
}

fn tea(buf: &mut [u32; 4], x: &[u32; 8]) {
    let (mut sum, mut b0, mut b1) = (0u32, buf[0], buf[1]);
    let [a, b, c, d] = [x[0], x[1], x[2], x[3]];
    for _ in 0..16 {
        sum = sum.wrapping_add(0x9E37_79B9);
        b0 = b0.wrapping_add((b1 << 4).wrapping_add(a) ^ b1.wrapping_add(sum) ^ (b1 >> 5).wrapping_add(b));
        b1 = b1.wrapping_add((b0 << 4).wrapping_add(c) ^ b0.wrapping_add(sum) ^ (b0 >> 5).wrapping_add(d));
    }
    buf[0] = buf[0].wrapping_add(b0);
    buf[1] = buf[1].wrapping_add(b1);
}

/// An ext4 filesystem being edited: reads see the edits so far.
pub struct Editor<'a> {
    file: &'a File,
    base: u64,
    len: u64,
    sb: Vec<u8>,
    block: u64,
    first_data_block: u64,
    blocks: u64,
    blocks_per_group: u64,
    inodes_per_group: u64,
    inodes: u64,
    inode_size: u64,
    desc_size: u64,
    groups: u64,
    incompat: u32,
    ro_compat: u32,
    /// `metadata_csum`'s seed: `s_checksum_seed`, or the CRC-32C of the UUID.
    csum_seed: Option<u32>,
    staged: BTreeMap<u64, Vec<u8>>,
}

/// A directory entry: name and inode.
type Entry = (Vec<u8>, u32);

/// One inode read: its number and raw bytes (`inode_size` of them).
struct Inode {
    ino: u32,
    raw: Vec<u8>,
}

impl Inode {
    fn mode(&self) -> u16 {
        u16_at(&self.raw, 0)
    }
    fn flags(&self) -> u32 {
        u32_at(&self.raw, 0x20)
    }
    fn size(&self) -> u64 {
        u64::from(u32_at(&self.raw, 0x04)) | (u64::from(u32_at(&self.raw, 0x6C)) << 32)
    }
    fn generation(&self) -> u32 {
        u32_at(&self.raw, 0x64)
    }
    fn file_acl(&self) -> u64 {
        u64::from(u32_at(&self.raw, 0x68)) | (u64::from(u16_at(&self.raw, 0x76)) << 32)
    }
}

impl<'a> Editor<'a> {
    /// The filesystem of `len` bytes at `base` in `file`; an error when it isn't ext4 or uses a
    /// feature this can't edit through.
    pub fn open(file: &'a File, base: u64, len: u64) -> io::Result<Editor<'a>> {
        if len < SUPERBLOCK + 1024 {
            return Err(bad("too small to hold an ext4 superblock"));
        }
        let mut sb = vec![0u8; 1024];
        file.read_exact_at(&mut sb, base + SUPERBLOCK)?;
        if u16_at(&sb, 0x38) != 0xEF53 {
            return Err(bad("no ext4 superblock (magic 0xEF53)"));
        }
        let log = u32_at(&sb, 0x18);
        if log > 6 {
            return Err(bad(format!("block size 1024 << {log} is not an ext4 block size")));
        }
        let block = 1024u64 << log;
        let (incompat, ro_compat) = (u32_at(&sb, 0x60), u32_at(&sb, 0x64));
        let named = [
            (INCOMPAT_RECOVER, "a journal that needs recovery"),
            (INCOMPAT_META_BG, "meta_bg"),
            (INCOMPAT_DIRDATA, "dirdata"),
            (INCOMPAT_ENCRYPT, "encryption"),
            (INCOMPAT_CASEFOLD, "casefolding"),
        ];
        if let Some((_, what)) = named.iter().find(|(bit, _)| incompat & bit != 0) {
            return Err(unsupported(format!("this ext4 filesystem has {what}, which adding a file doesn't handle")));
        }
        if incompat & !INCOMPAT_KNOWN != 0 {
            return Err(unsupported(format!("unknown incompatible ext4 features {:#x}", incompat & !INCOMPAT_KNOWN)));
        }
        if incompat & INCOMPAT_EXTENTS == 0 {
            return Err(unsupported("an ext4 filesystem without extents (ext2/3-style block maps)"));
        }
        if ro_compat & RO_COMPAT_BIGALLOC != 0 {
            return Err(unsupported("bigalloc"));
        }
        let is64 = incompat & INCOMPAT_64BIT != 0;
        let desc_size = if is64 { u64::from(u16_at(&sb, 0xFE)).max(32) } else { 32 };
        let inode_size = if u32_at(&sb, 0x4C) == 0 { 128 } else { u64::from(u16_at(&sb, 0x58)) };
        let blocks = u64::from(u32_at(&sb, 0x04)) | if is64 { u64::from(u32_at(&sb, 0x150)) << 32 } else { 0 };
        let (blocks_per_group, inodes_per_group) = (u64::from(u32_at(&sb, 0x20)), u64::from(u32_at(&sb, 0x28)));
        let first_data_block = u64::from(u32_at(&sb, 0x14));
        if inode_size < 128 || inodes_per_group == 0 || blocks_per_group == 0 || blocks <= first_data_block {
            return Err(bad("superblock has no inodes or blocks"));
        }
        if blocks.saturating_mul(block) > len {
            return Err(bad(format!("the filesystem's {blocks} blocks are past the {len} bytes it is in")));
        }
        if blocks_per_group > 8 * block || inodes_per_group > 8 * block {
            return Err(bad("a group bigger than its bitmap"));
        }
        let csum_seed = (ro_compat & RO_COMPAT_METADATA_CSUM != 0)
            .then(|| if incompat & INCOMPAT_CSUM_SEED != 0 { u32_at(&sb, 0x270) } else { crc32c(!0, &sb[0x68..0x78]) });
        Ok(Editor {
            file,
            base,
            len,
            block,
            first_data_block,
            blocks,
            blocks_per_group,
            inodes_per_group,
            inodes: u64::from(u32_at(&sb, 0x00)),
            inode_size,
            desc_size,
            groups: (blocks - first_data_block).div_ceil(blocks_per_group),
            incompat,
            ro_compat,
            csum_seed,
            sb,
            staged: BTreeMap::new(),
        })
    }

    /// The edits so far, as (byte offset in the filesystem, block) in offset order.
    pub fn writes(&self) -> Vec<(u64, Vec<u8>)> {
        self.staged.iter().map(|(&n, b)| (n * self.block, b.clone())).collect()
    }

    fn block_mut(&mut self, n: u64) -> io::Result<&mut Vec<u8>> {
        if !self.staged.contains_key(&n) {
            let b = self.read_block(n)?;
            self.staged.insert(n, b);
        }
        Ok(self.staged.get_mut(&n).expect("staged"))
    }

    fn read_block(&self, n: u64) -> io::Result<Vec<u8>> {
        if let Some(b) = self.staged.get(&n) {
            return Ok(b.clone());
        }
        if n >= self.blocks {
            return Err(bad(format!("block {n} is past the filesystem's {} blocks", self.blocks)));
        }
        let off = n * self.block;
        if off + self.block > self.len {
            return Err(bad(format!("block {n} is past the filesystem's bytes")));
        }
        let mut b = vec![0u8; self.block as usize];
        self.file.read_exact_at(&mut b, self.base + off)?;
        Ok(b)
    }

    /// Reads `len` bytes at byte `off` through the staged blocks.
    fn read_bytes(&self, off: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut at = off;
        while out.len() < len {
            let b = self.read_block(at / self.block)?;
            let i = (at % self.block) as usize;
            let n = (len - out.len()).min(b.len() - i);
            out.extend_from_slice(&b[i..i + n]);
            at += n as u64;
        }
        Ok(out)
    }

    fn write_bytes(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        let mut done = 0;
        while done < data.len() {
            let at = off + done as u64;
            let bs = self.block as usize;
            let b = self.block_mut(at / self.block)?;
            let i = (at as usize) % bs;
            let n = (data.len() - done).min(bs - i);
            b[i..i + n].copy_from_slice(&data[done..done + n]);
            done += n;
        }
        Ok(())
    }

    fn desc_offset(&self, group: u64) -> u64 {
        (self.first_data_block + 1) * self.block + group * self.desc_size
    }

    fn desc(&self, group: u64) -> io::Result<Vec<u8>> {
        self.read_bytes(self.desc_offset(group), self.desc_size as usize)
    }

    fn desc_field(&self, d: &[u8], lo: usize, hi: usize, wide: bool) -> u64 {
        let lo = if wide { u64::from(u32_at(d, lo)) } else { u64::from(u16_at(d, lo)) };
        if self.incompat & INCOMPAT_64BIT != 0 && self.desc_size >= 64 {
            let hi = if wide { u64::from(u32_at(d, hi)) } else { u64::from(u16_at(d, hi)) };
            lo | (hi << if wide { 32 } else { 16 })
        } else {
            lo
        }
    }

    fn set_desc_count(&self, d: &mut [u8], lo: usize, hi: usize, v: u64) {
        put16(d, lo, v as u16);
        if self.incompat & INCOMPAT_64BIT != 0 && self.desc_size >= 64 {
            put16(d, hi, (v >> 16) as u16);
        }
    }

    fn write_desc(&mut self, group: u64, mut d: Vec<u8>) -> io::Result<()> {
        if let Some(seed) = self.csum_seed {
            put16(&mut d, 0x1E, 0);
            let c = crc32c(crc32c(seed, &(group as u32).to_le_bytes()), &d);
            put16(&mut d, 0x1E, c as u16);
        } else if self.ro_compat & RO_COMPAT_GDT_CSUM != 0 {
            let mut c = crc16(!0, &self.sb[0x68..0x78]);
            c = crc16(c, &(group as u32).to_le_bytes());
            c = crc16(c, &d[..0x1E]);
            if d.len() > 0x20 {
                c = crc16(c, &d[0x20..]);
            }
            put16(&mut d, 0x1E, c);
        }
        self.write_bytes(self.desc_offset(group), &d)
    }

    /// Whether group descriptors' uninit flags mean anything (they need group checksums).
    fn has_group_csums(&self) -> bool {
        self.ro_compat & (RO_COMPAT_GDT_CSUM | RO_COMPAT_METADATA_CSUM) != 0
    }

    fn inode_offset(&self, ino: u32) -> io::Result<u64> {
        if ino == 0 || u64::from(ino) > self.inodes {
            return Err(bad(format!("inode {ino} is out of range")));
        }
        let (group, index) = ((u64::from(ino) - 1) / self.inodes_per_group, (u64::from(ino) - 1) % self.inodes_per_group);
        let d = self.desc(group)?;
        let table = self.desc_field(&d, 0x08, 0x28, true);
        table
            .checked_mul(self.block)
            .and_then(|t| t.checked_add(index * self.inode_size))
            .ok_or_else(|| bad(format!("inode {ino}'s table at block {table} overflows")))
    }

    fn inode(&self, ino: u32) -> io::Result<Inode> {
        let raw = self.read_bytes(self.inode_offset(ino)?, self.inode_size as usize)?;
        Ok(Inode { ino, raw })
    }

    fn write_inode(&mut self, ino: u32, mut raw: Vec<u8>) -> io::Result<()> {
        if let Some(seed) = self.csum_seed {
            let extra = if self.inode_size > 128 { u16_at(&raw, 0x80) } else { 0 };
            let hi = self.inode_size > 128 && extra >= 4;
            put16(&mut raw, 0x7C, 0);
            if hi {
                put16(&mut raw, 0x82, 0);
            }
            let s = crc32c(crc32c(seed, &ino.to_le_bytes()), &u32_at(&raw, 0x64).to_le_bytes());
            let c = crc32c(s, &raw);
            put16(&mut raw, 0x7C, c as u16);
            if hi {
                put16(&mut raw, 0x82, (c >> 16) as u16);
            }
        }
        let off = self.inode_offset(ino)?;
        self.write_bytes(off, &raw)
    }

    /// The (logical, physical, length) runs of an inode's extent tree.
    fn extents(&self, inode: &Inode) -> io::Result<Vec<(u64, u64, u64)>> {
        if inode.flags() & EXTENTS_FL == 0 {
            return Err(unsupported(format!("inode {} maps blocks without extents", inode.ino)));
        }
        let mut out = Vec::new();
        let mut budget = inode.size().div_ceil(self.block) + 16;
        self.walk(&inode.raw[0x28..0x64], MAX_DEPTH, &mut budget, &mut out)?;
        Ok(out)
    }

    fn walk(&self, node: &[u8], depth_left: u16, budget: &mut u64, out: &mut Vec<(u64, u64, u64)>) -> io::Result<()> {
        if node.len() < 12 || u16_at(node, 0) != EXTENT_MAGIC {
            return Err(bad("bad extent header"));
        }
        let (entries, depth) = (usize::from(u16_at(node, 2)), u16_at(node, 6));
        if depth > depth_left || 12 + entries * 12 > node.len() {
            return Err(bad("corrupt extent tree"));
        }
        for e in node[12..12 + entries * 12].as_chunks::<12>().0 {
            *budget = budget.checked_sub(1).ok_or_else(|| bad("the extent tree has more runs than the file has blocks"))?;
            if depth == 0 {
                // In order, not overlapping the run before, and inside the filesystem, as the
                // kernel checks a leaf: `map` and the editor's writes then stay in this file's
                // blocks.
                let next = out.last().map_or(0, |&(l, _, n)| l + n);
                match leaf_run(next, u32_at(e, 0), u16_at(e, 4), u16_at(e, 6), u32_at(e, 8), self.blocks) {
                    LeafRun::Run { logical, physical, len } => out.push((logical, physical, len)),
                    LeafRun::Corrupt => return Err(bad("corrupt extent: empty, out of order or past the filesystem")),
                }
            } else {
                let leaf = (u64::from(u16_at(e, 8)) << 32) | u64::from(u32_at(e, 4));
                self.walk(&self.read_block(leaf)?, depth - 1, budget, out)?;
            }
        }
        Ok(())
    }

    /// The physical block of logical block `n` of `inode`.
    fn map(&self, inode: &Inode, n: u64) -> io::Result<u64> {
        self.extents(inode)?
            .into_iter()
            .find(|&(l, p, len)| p != 0 && (l..l + len).contains(&n))
            .map(|(l, p, _)| p + n - l)
            .ok_or_else(|| bad(format!("inode {} has no block {n}", inode.ino)))
    }

    fn contents(&self, inode: &Inode) -> io::Result<Vec<u8>> {
        let size = inode.size();
        if size > MAX_FILE {
            return Err(bad(format!("{size} bytes is more than the {MAX_FILE} this reads")));
        }
        if inode.flags() & INLINE_DATA_FL != 0 {
            return Err(unsupported(format!("inode {} keeps its data inline", inode.ino)));
        }
        let mut out = vec![0u8; size as usize];
        for (logical, physical, len) in self.extents(inode)? {
            for i in 0..len {
                let at = (logical + i).saturating_mul(self.block);
                if at >= size {
                    break;
                }
                if physical != 0 {
                    let b = self.read_block(physical + i)?;
                    let end = (at + self.block).min(size);
                    out[at as usize..end as usize].copy_from_slice(&b[..(end - at) as usize]);
                }
            }
        }
        Ok(out)
    }

    /// The (name, inode) entries of a directory (a hashed one is read linearly).
    fn entries(&self, dir: &Inode) -> io::Result<Vec<Entry>> {
        if dir.mode() & S_IFMT != S_IFDIR {
            return Err(Error::new(ErrorKind::NotADirectory, format!("inode {} is not a directory", dir.ino)));
        }
        let data = self.contents(dir)?;
        let mut out = Vec::new();
        for block in data.chunks(self.block as usize) {
            let mut off = 0;
            while off + 8 <= block.len() {
                let (child, rec_len, name_len) = (u32_at(block, off), usize::from(u16_at(block, off + 4)), usize::from(block[off + 6]));
                if rec_len < 8 || off + rec_len > block.len() || 8 + name_len > rec_len {
                    return Err(bad(format!("corrupt directory entry in inode {} at {off}", dir.ino)));
                }
                if child != 0 {
                    out.push((block[off + 8..off + 8 + name_len].to_vec(), child));
                }
                off += rec_len;
            }
        }
        Ok(out)
    }

    fn lookup(&self, path: &str) -> io::Result<u32> {
        let mut ino = ROOT_INO;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            ino = self
                .entries(&self.inode(ino)?)?
                .into_iter()
                .find(|(name, _)| name == part.as_bytes())
                .map(|(_, child)| child)
                .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("{path}: no {part}")))?;
        }
        Ok(ino)
    }

    /// The names in directory `path`, sorted, without `.` and `..`.
    pub fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let mut names: Vec<String> = self
            .entries(&self.inode(self.lookup(path)?)?)?
            .into_iter()
            .map(|(n, _)| String::from_utf8_lossy(&n).into_owned())
            .filter(|n| n != "." && n != "..")
            .collect();
        names.sort();
        Ok(names)
    }

    /// The contents of regular file `path`, the edits included.
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let inode = self.inode(self.lookup(path)?)?;
        if inode.mode() & S_IFMT != S_IFREG {
            return Err(bad(format!("{path} is not a regular file")));
        }
        self.contents(&inode)
    }

    /// Adds regular file `name` holding `data` to directory `dir`, owned, labeled and moded as
    /// the first regular file already there (in a directory without one: owned and labeled as
    /// the directory, mode 0644). An error, with nothing staged, when `name` exists or there is
    /// no room.
    pub fn add_file(&mut self, dir: &str, name: &str, data: &[u8]) -> io::Result<()> {
        let (parent, entries) = self.prepare(dir, name)?;
        let mut template = None;
        for (_, ino) in entries.iter().filter(|(n, _)| n != b"." && n != b"..") {
            let i = self.inode(*ino)?;
            if i.mode() & S_IFMT == S_IFREG && i.flags() & INLINE_DATA_FL == 0 {
                template = Some(i);
                break;
            }
        }
        // An empty directory: its own owner and label, mode 0644.
        let template = template.unwrap_or_else(|| {
            let mut raw = parent.raw.clone();
            put16(&mut raw, 0, S_IFREG | 0o644);
            Inode { ino: parent.ino, raw }
        });
        self.atomically(|ed| ed.create(&parent, name, &template, Some(data)))
    }

    /// [`Editor::add_file`], with owner, mode and label copied from regular file `like`.
    pub fn add_file_like(&mut self, dir: &str, name: &str, data: &[u8], like: &str) -> io::Result<()> {
        let (parent, _) = self.prepare(dir, name)?;
        let template = self.inode(self.lookup(like)?)?;
        if template.mode() & S_IFMT != S_IFREG || template.flags() & INLINE_DATA_FL != 0 {
            return Err(unsupported(format!("{like} is not a regular file with its data in blocks")));
        }
        self.atomically(|ed| ed.create(&parent, name, &template, Some(data)))
    }

    /// Adds empty directory `name` to directory `dir`, owned, labeled and moded as `dir`.
    pub fn add_dir(&mut self, dir: &str, name: &str) -> io::Result<()> {
        let (parent, _) = self.prepare(dir, name)?;
        if parent.flags() & INLINE_DATA_FL != 0 {
            return Err(unsupported(format!("{dir} keeps its entries inline")));
        }
        let template = Inode { ino: parent.ino, raw: parent.raw.clone() };
        self.atomically(|ed| ed.create(&parent, name, &template, None))
    }

    /// Directory `dir`'s inode and entries, when `name` is a valid new name in it.
    fn prepare(&self, dir: &str, name: &str) -> io::Result<(Inode, Vec<Entry>)> {
        if name.is_empty() || name.len() > 255 || name.contains('/') || name == "." || name == ".." {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{name:?} is not a file name")));
        }
        let parent = self.inode(self.lookup(dir)?)?;
        let entries = self.entries(&parent)?;
        if entries.iter().any(|(n, _)| n == name.as_bytes()) {
            return Err(Error::new(ErrorKind::AlreadyExists, format!("{dir}/{name} exists")));
        }
        Ok((parent, entries))
    }

    /// Runs `edit`, keeping its changes only if it succeeds.
    fn atomically(&mut self, edit: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        let (saved, sb) = (self.staged.clone(), self.sb.clone());
        let result = edit(self);
        if result.is_err() {
            self.staged = saved;
            self.sb = sb;
        }
        result
    }

    /// A new inode copied from `template`, with `data` (a regular file) or one block of `.` and
    /// `..` (a directory, `data` None), entered in `dir` as `name`.
    fn create(&mut self, dir: &Inode, name: &str, template: &Inode, data: Option<&[u8]>) -> io::Result<()> {
        let len = data.map_or(self.block, |d| d.len() as u64);
        let nblocks = len.div_ceil(self.block).max(1);
        if nblocks > 32768 {
            return Err(unsupported("a file bigger than one extent"));
        }
        // The directory entry's block first: the most likely thing to have no room.
        let (dir_block, at) = self.room_for(dir, name.as_bytes())?;
        let ino = self.alloc_inode(data.is_none())?;
        let start = self.alloc_blocks(nblocks)?;
        match data {
            Some(data) => {
                for i in 0..nblocks {
                    let mut b = vec![0u8; self.block as usize];
                    let from = (i * self.block) as usize;
                    let chunk = &data[from.min(data.len())..(from + self.block as usize).min(data.len())];
                    b[..chunk.len()].copy_from_slice(chunk);
                    self.staged.insert(start + i, b);
                }
            }
            None => {
                let mut b = vec![0u8; self.block as usize];
                let tail = if self.csum_seed.is_some() { 12 } else { 0 };
                let end = b.len() - tail;
                put32(&mut b, 0, ino);
                put16(&mut b, 4, 12);
                b[6] = 1;
                b[8] = b'.';
                put32(&mut b, 12, dir.ino);
                put16(&mut b, 16, (end - 12) as u16);
                b[18] = 2;
                b[20..22].copy_from_slice(b"..");
                if self.incompat & INCOMPAT_FILETYPE != 0 {
                    b[7] = 2;
                    b[19] = 2;
                }
                if let Some(seed) = self.csum_seed {
                    put16(&mut b, end + 4, 12);
                    b[end + 7] = 0xDE;
                    let s = crc32c(crc32c(seed, &ino.to_le_bytes()), &template.generation().to_le_bytes());
                    let c = crc32c(s, &b[..end]);
                    put32(&mut b, end + 8, c);
                }
                self.staged.insert(start, b);
            }
        }
        let mut raw = template.raw.clone();
        let acl = template.file_acl();
        if acl != 0 {
            self.share_xattr_block(acl)?;
        }
        put32(&mut raw, 0x04, len as u32);
        put32(&mut raw, 0x6C, (len >> 32) as u32);
        put16(&mut raw, 0x1A, if data.is_some() { 1 } else { 2 }); // links
        let sectors = (nblocks + u64::from(acl != 0)) * (self.block / 512);
        put32(&mut raw, 0x1C, sectors as u32);
        put16(&mut raw, 0x74, (sectors >> 32) as u16);
        let flags = (template.flags() | EXTENTS_FL) & !(INLINE_DATA_FL | HUGE_FILE_FL | INDEX_FL);
        put32(&mut raw, 0x20, flags);
        raw[0x28..0x64].fill(0);
        put16(&mut raw, 0x28, EXTENT_MAGIC);
        put16(&mut raw, 0x2A, 1);
        put16(&mut raw, 0x2C, 4);
        put16(&mut raw, 0x2E, 0);
        put32(&mut raw, 0x34, 0);
        put16(&mut raw, 0x38, nblocks as u16);
        put16(&mut raw, 0x3A, (start >> 32) as u16);
        put32(&mut raw, 0x3C, start as u32);
        self.write_inode(ino, raw)?;
        self.insert_entry(dir, dir_block, at, name.as_bytes(), ino, if data.is_some() { 1 } else { 2 })?;
        if data.is_none() {
            // The new directory's `..` links its parent once more (dir_nlink: 1 past 64999).
            let mut parent = self.inode(dir.ino)?.raw;
            let links = u16_at(&parent, 0x1A);
            if (2..64999).contains(&links) {
                put16(&mut parent, 0x1A, links + 1);
                self.write_inode(dir.ino, parent)?;
            }
        }
        self.write_superblock()
    }

    /// A shared extended-attribute block gets one more user.
    fn share_xattr_block(&mut self, n: u64) -> io::Result<()> {
        let seed = self.csum_seed;
        let b = self.block_mut(n)?;
        if u32_at(b, 0) != XATTR_MAGIC {
            return Err(bad(format!("block {n} is not an extended-attribute block")));
        }
        let refs = u32_at(b, 4);
        if refs >= 1024 {
            return Err(full(format!("extended-attribute block {n} already has {refs} users")));
        }
        put32(b, 4, refs + 1);
        if let Some(seed) = seed {
            put32(b, 0x10, 0);
            let c = crc32c(crc32c(seed, &n.to_le_bytes()), b);
            put32(b, 0x10, c);
        }
        Ok(())
    }

    /// The physical block and offset of an entry in `dir` with room for `name`: a free entry big
    /// enough, or one with enough slack after its name. In a hashed directory, only the leaf
    /// `name` hashes to.
    fn room_for(&self, dir: &Inode, name: &[u8]) -> io::Result<(u64, usize)> {
        let need = rec_len(name.len());
        let leaves: Vec<u64> = if dir.flags() & INDEX_FL != 0 && self.compat() & COMPAT_DIR_INDEX != 0 {
            vec![self.leaf_for(dir, name)?]
        } else {
            (0..dir.size().div_ceil(self.block)).collect()
        };
        let tail = if self.csum_seed.is_some() { 12 } else { 0 };
        for logical in leaves {
            let physical = self.map(dir, logical)?;
            let b = self.read_block(physical)?;
            let end = b.len() - tail;
            let mut off = 0;
            while off + 8 <= end {
                let (child, rl, nl) = (u32_at(&b, off), usize::from(u16_at(&b, off + 4)), usize::from(b[off + 6]));
                if rl < 8 || off + rl > end {
                    return Err(bad(format!("corrupt directory entry in inode {} at {off}", dir.ino)));
                }
                let used = if child == 0 { 0 } else { rec_len(nl) };
                if rl - used >= need {
                    return Ok((physical, off));
                }
                off += rl;
            }
        }
        Err(full(format!("directory inode {} has no room for another entry here (this adds no directory blocks)", dir.ino)))
    }

    fn compat(&self) -> u32 {
        u32_at(&self.sb, 0x5C)
    }

    /// The logical block of the leaf a hashed directory files `name` in.
    fn leaf_for(&self, dir: &Inode, name: &[u8]) -> io::Result<u64> {
        let root = self.read_block(self.map(dir, 0)?)?;
        // The root: "." (12 bytes) and ".." spanning the block, then dx_root_info.
        let (version, info_len, levels) = (root[0x1C], usize::from(root[0x1D]), root[0x1E]);
        if levels > 2 {
            return Err(bad(format!("a hashed directory {levels} levels deep")));
        }
        let unsigned = u32_at(&self.sb, 0x160) & 0x2 != 0;
        let version = if version <= 2 && unsigned { version + 3 } else { version };
        let seed = [u32_at(&self.sb, 0xEC), u32_at(&self.sb, 0xF0), u32_at(&self.sb, 0xF4), u32_at(&self.sb, 0xF8)];
        let hash = dx_hash(name, version, seed)?;
        let mut node = root;
        let mut at = 0x18 + info_len;
        for level in 0..=levels {
            if at + 8 > node.len() {
                return Err(bad("a hashed directory's index is past its block"));
            }
            let count = usize::from(u16_at(&node, at + 2));
            if count == 0 || at + count * 8 > node.len() {
                return Err(bad("a hashed directory's index has a bad count"));
            }
            // Entry 0 holds (limit, count, block); the rest (hash, block), ascending.
            let mut pick = u32_at(&node, at + 4);
            for i in 1..count {
                let e = at + i * 8;
                if u32_at(&node, e) & !1 > hash {
                    break;
                }
                pick = u32_at(&node, e + 4);
            }
            if level == levels {
                return Ok(u64::from(pick));
            }
            node = self.read_block(self.map(dir, u64::from(pick))?)?;
            at = 8;
        }
        unreachable!("the loop returns at the last level")
    }

    fn insert_entry(&mut self, dir: &Inode, block: u64, at: usize, name: &[u8], ino: u32, kind: u8) -> io::Result<()> {
        let filetype = self.incompat & INCOMPAT_FILETYPE != 0;
        let seed = self.csum_seed.map(|s| crc32c(crc32c(s, &dir.ino.to_le_bytes()), &dir.generation().to_le_bytes()));
        let b = self.block_mut(block)?;
        let (child, rl, nl) = (u32_at(b, at), usize::from(u16_at(b, at + 4)), usize::from(b[at + 6]));
        let new_at = if child == 0 {
            at
        } else {
            let used = rec_len(nl);
            put16(b, at + 4, used as u16);
            at + used
        };
        let new_len = if child == 0 { rl } else { rl - rec_len(nl) };
        put32(b, new_at, ino);
        put16(b, new_at + 4, new_len as u16);
        b[new_at + 6] = name.len() as u8;
        b[new_at + 7] = if filetype { kind } else { 0 };
        b[new_at + 8..new_at + 8 + name.len()].copy_from_slice(name);
        b[new_at + 8 + name.len()..new_at + new_len].fill(0);
        if let Some(s) = seed {
            let end = b.len() - 12;
            if !(u32_at(b, end) == 0 && u16_at(b, end + 4) == 12 && b[end + 7] == 0xDE) {
                return Err(bad(format!("directory block {block} has no checksum tail")));
            }
            let c = crc32c(s, &b[..end]);
            put32(b, end + 8, c);
        }
        Ok(())
    }

    /// Takes the first free inode past the reserved ones, and marks it used (counted as a
    /// directory when `dir`).
    fn alloc_inode(&mut self, dir: bool) -> io::Result<u32> {
        let first_ino = u64::from(u32_at(&self.sb, 0x54)).max(11);
        for g in 0..self.groups {
            let mut d = self.desc(g)?;
            let free = self.desc_field(&d, 0x0E, 0x2E, false);
            if free == 0 {
                continue;
            }
            let uninit = self.has_group_csums() && u16_at(&d, 0x12) & BG_INODE_UNINIT != 0;
            let bitmap_at = self.desc_field(&d, 0x04, 0x24, true);
            let mut bitmap = if uninit { vec![0u8; self.block as usize] } else { self.read_block(bitmap_at)? };
            let Some(index) = (0..self.inodes_per_group).find(|&i| {
                let ino = g * self.inodes_per_group + i + 1;
                let Bit { byte, mask } = bit(i);
                ino >= first_ino && bitmap[byte as usize] & mask == 0
            }) else {
                continue;
            };
            if uninit {
                // Bits past the group's inodes read as used, as e2fsck expects.
                for i in self.inodes_per_group..8 * self.block {
                    let Bit { byte, mask } = bit(i);
                    bitmap[byte as usize] |= mask;
                }
                let flags = u16_at(&d, 0x12) & !BG_INODE_UNINIT;
                put16(&mut d, 0x12, flags);
            }
            let Bit { byte, mask } = bit(index);
            bitmap[byte as usize] |= mask;
            self.set_desc_count(&mut d, 0x0E, 0x2E, free - 1);
            if dir {
                let dirs = self.desc_field(&d, 0x10, 0x30, false);
                self.set_desc_count(&mut d, 0x10, 0x30, dirs + 1);
            }
            if self.has_group_csums() {
                let unused = self.desc_field(&d, 0x1C, 0x32, false);
                if index >= self.inodes_per_group - unused {
                    self.set_desc_count(&mut d, 0x1C, 0x32, self.inodes_per_group - index - 1);
                }
            }
            if let Some(seed) = self.csum_seed {
                let c = crc32c(seed, &bitmap[..(self.inodes_per_group / 8) as usize]);
                put16(&mut d, 0x1A, c as u16);
                if self.desc_size >= 0x3C {
                    put16(&mut d, 0x3A, (c >> 16) as u16);
                }
            }
            self.staged.insert(bitmap_at, bitmap);
            self.write_desc(g, d)?;
            let free = u32_at(&self.sb, 0x10);
            put32(&mut self.sb, 0x10, free.saturating_sub(1));
            let ino = g * self.inodes_per_group + index + 1;
            return Ok(ino as u32);
        }
        Err(full("no free inode in the filesystem"))
    }

    /// Takes the first run of `n` free blocks in a group whose bitmap is written, and marks them used.
    fn alloc_blocks(&mut self, n: u64) -> io::Result<u64> {
        for g in 0..self.groups {
            let mut d = self.desc(g)?;
            let free = self.desc_field(&d, 0x0C, 0x2C, false);
            if free < n || (self.has_group_csums() && u16_at(&d, 0x12) & BG_BLOCK_UNINIT != 0) {
                continue;
            }
            let bitmap_at = self.desc_field(&d, 0x00, 0x20, true);
            let mut bitmap = self.read_block(bitmap_at)?;
            // The group's blocks, inside the filesystem and no more than its bitmap holds
            // (`open` refuses groups bigger than a block's bits).
            let GroupSpan::Blocks { start: group_start, count: in_group } =
                group_span(self.first_data_block, g, self.blocks_per_group, self.blocks)
            else {
                continue;
            };
            let mut run = 0;
            let mut found = None;
            for i in 0..in_group {
                let Bit { byte, mask } = bit(i);
                match free_run(run, i, bitmap[byte as usize] & mask == 0, n) {
                    FreeRun::Found { first } => {
                        found = Some(first);
                        break;
                    }
                    FreeRun::Counting { run: r } => run = r,
                }
            }
            let Some(first) = found else {
                continue;
            };
            for i in first..first + n {
                let Bit { byte, mask } = bit(i);
                bitmap[byte as usize] |= mask;
            }
            self.set_desc_count(&mut d, 0x0C, 0x2C, free - n);
            if let Some(seed) = self.csum_seed {
                let c = crc32c(seed, &bitmap[..(self.blocks_per_group / 8) as usize]);
                put16(&mut d, 0x18, c as u16);
                if self.desc_size >= 0x3C {
                    put16(&mut d, 0x38, (c >> 16) as u16);
                }
            }
            self.staged.insert(bitmap_at, bitmap);
            self.write_desc(g, d)?;
            let free = u64::from(u32_at(&self.sb, 0x0C))
                | if self.incompat & INCOMPAT_64BIT != 0 { u64::from(u32_at(&self.sb, 0x158)) << 32 } else { 0 };
            let free = free.saturating_sub(n);
            put32(&mut self.sb, 0x0C, free as u32);
            if self.incompat & INCOMPAT_64BIT != 0 {
                put32(&mut self.sb, 0x158, (free >> 32) as u32);
            }
            return Ok(group_start + first);
        }
        Err(full(format!("no run of {n} free blocks in a group with a written bitmap")))
    }

    fn write_superblock(&mut self) -> io::Result<()> {
        let mut sb = self.sb.clone();
        if self.csum_seed.is_some() {
            let c = crc32c(!0, &sb[..0x3FC]);
            put32(&mut sb, 0x3FC, c);
        }
        self.sb = sb.clone();
        self.write_bytes(SUPERBLOCK, &sb)
    }
}

/// The bytes a directory entry for a name of `len` bytes takes.
fn rec_len(len: usize) -> usize {
    (8 + len).next_multiple_of(4)
}

#[cfg(test)]
mod tests;
