//! Reading one file out of an ext4 filesystem, without mounting it or any `debugfs`.
//!
//! `emu -debug-boot` takes the userdebug SELinux policy from a `google_apis` system image's
//! `system` partition (an ext4 filesystem inside the image's super partition). What this reads is
//! what Android's ext4 images use: extent-mapped files and directories (any tree depth), linear or
//! hashed directories (a hashed one is read linearly: its index blocks look like empty entries),
//! 32- or 64-bit group descriptors, and inline data for small files. Block-mapped (ext2/3-style)
//! files are refused with a clear error. Every offset is checked against the filesystem's length,
//! and a file larger than [`MAX_FILE`] is refused, so a damaged image is an error, never a huge
//! allocation.

use crate::hostfs::FileExt;
use emu_blockmath::{LeafRun, extent_len, extent_start, extent_unwritten, leaf_run};
use std::fs::File;
use std::io::{self, Error, ErrorKind};

/// The largest file [`Reader::read`] returns.
pub const MAX_FILE: u64 = 64 << 20;

const SUPERBLOCK: u64 = 1024;
const INCOMPAT_64BIT: u32 = 0x80;
const EXTENTS_FL: u32 = 0x80000;
const INLINE_DATA_FL: u32 = 0x1000_0000;
const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;
const ROOT_INO: u32 = 2;
/// Deeper extent trees than this are corrupt (ext4's own limit is 5).
const MAX_DEPTH: u16 = 5;
/// The longest symbolic link target ext4 has (one block, `PATH_MAX`).
const MAX_LINK: u64 = 4096;
/// The most entries [`Reader::tree`] lists.
const MAX_ENTRIES: usize = 1 << 20;
/// How much of a file [`Reader::copy_to`] holds in memory at a time.
const COPY: u64 = 1 << 20;
/// Extent runs (and index nodes followed) a file may have beyond one per block of its size.
const EXTENT_SLACK: u64 = 16;

fn bad(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, what.into())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// An ext4 filesystem at `base` in a file (a partition inside a disk image, or a whole image).
pub struct Reader<'a> {
    file: &'a File,
    base: u64,
    len: u64,
    block: u64,
    inode_size: u64,
    inodes_per_group: u64,
    inodes: u64,
    desc_size: u64,
    gdt: u64,
    incompat: u32,
}

/// What an entry of [`Reader::tree`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Dir,
    /// A regular file of this many bytes.
    File(u64),
    /// A symbolic link to this target.
    Link(Vec<u8>),
}

/// One entry of [`Reader::tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The names from the root down; empty for the root itself. No name is empty, `.` or `..`, or holds a `/` or a NUL.
    pub path: Vec<Vec<u8>>,
    pub kind: Kind,
    /// The permission bits, with setuid, setgid and sticky.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    ino: u32,
}

/// One inode's fields that reading needs.
struct Inode {
    mode: u16,
    uid: u32,
    gid: u32,
    links: u16,
    size: u64,
    flags: u32,
    i_block: [u8; 60],
}

impl<'a> Reader<'a> {
    /// The filesystem of `len` bytes at `base` in `file`; an error when it isn't ext2/3/4.
    pub fn open(file: &'a File, base: u64, len: u64) -> io::Result<Reader<'a>> {
        let mut sb = [0u8; 1024];
        if len < SUPERBLOCK + 1024 {
            return Err(bad("too small to hold an ext4 superblock"));
        }
        file.read_exact_at(&mut sb, base + SUPERBLOCK)?;
        if u16_at(&sb, 0x38) != 0xEF53 {
            return Err(bad("no ext4 superblock (magic 0xEF53)"));
        }
        let log = u32_at(&sb, 0x18);
        if log > 6 {
            return Err(bad(format!("block size 1024 << {log} is not an ext4 block size")));
        }
        let block = 1024u64 << log;
        let incompat = u32_at(&sb, 0x60);
        let inode_size = if u32_at(&sb, 0x4C) == 0 { 128 } else { u64::from(u16_at(&sb, 0x58)) };
        let desc_size = if incompat & INCOMPAT_64BIT != 0 { u64::from(u16_at(&sb, 0xFE)).max(32) } else { 32 };
        let inodes_per_group = u64::from(u32_at(&sb, 0x28));
        if inode_size < 128 || inodes_per_group == 0 {
            return Err(bad("superblock has no inodes"));
        }
        // The group descriptors follow the superblock's block.
        let gdt = u64::from(u32_at(&sb, 0x14)) + 1;
        Ok(Reader { file, base, len, block, inode_size, inodes_per_group, inodes: u64::from(u32_at(&sb, 0x00)), desc_size, gdt, incompat })
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        match off.checked_add(buf.len() as u64) {
            Some(end) if end <= self.len => self.file.read_exact_at(buf, self.base + off),
            _ => Err(bad(format!("offset {off} is past the filesystem's {} bytes", self.len))),
        }
    }

    fn read_block(&self, n: u64) -> io::Result<Vec<u8>> {
        let mut b = vec![0u8; self.block as usize];
        let off = n.checked_mul(self.block).ok_or_else(|| bad(format!("block {n} overflows")))?;
        self.read_at(off, &mut b)?;
        Ok(b)
    }

    fn inode(&self, ino: u32) -> io::Result<Inode> {
        if ino == 0 || u64::from(ino) > self.inodes {
            return Err(bad(format!("inode {ino} is out of range")));
        }
        let (group, index) = ((u64::from(ino) - 1) / self.inodes_per_group, (u64::from(ino) - 1) % self.inodes_per_group);
        let mut desc = vec![0u8; self.desc_size as usize];
        let at = self.gdt.checked_mul(self.block).and_then(|g| g.checked_add(group.checked_mul(self.desc_size)?));
        self.read_at(at.ok_or_else(|| bad(format!("inode {ino}'s group descriptor overflows")))?, &mut desc)?;
        let mut table = u64::from(u32_at(&desc, 0x08));
        if self.incompat & INCOMPAT_64BIT != 0 && self.desc_size >= 64 {
            table |= u64::from(u32_at(&desc, 0x28)) << 32;
        }
        let mut raw = [0u8; 128];
        let at = table.checked_mul(self.block).and_then(|t| t.checked_add(index.checked_mul(self.inode_size)?));
        self.read_at(at.ok_or_else(|| bad(format!("inode {ino}'s table at block {table} overflows")))?, &mut raw)?;
        let mut i_block = [0u8; 60];
        i_block.copy_from_slice(&raw[0x28..0x64]);
        Ok(Inode {
            mode: u16_at(&raw, 0),
            uid: u32::from(u16_at(&raw, 0x02)) | (u32::from(u16_at(&raw, 0x78)) << 16),
            gid: u32::from(u16_at(&raw, 0x18)) | (u32::from(u16_at(&raw, 0x7A)) << 16),
            links: u16_at(&raw, 0x1A),
            size: u64::from(u32_at(&raw, 0x04)) | (u64::from(u32_at(&raw, 0x6C)) << 32),
            flags: u32_at(&raw, 0x20),
            i_block,
        })
    }

    /// The (logical block, physical block, length) runs of an extent tree rooted in `node`. `budget`
    /// is how many more runs and index nodes may be followed: index entries that all point at the
    /// same block would otherwise multiply the work at each level.
    fn extents(&self, node: &[u8], depth_left: u16, budget: &mut u64, out: &mut Vec<(u64, u64, u64)>) -> io::Result<()> {
        if node.len() < 12 || u16_at(node, 0) != 0xF30A {
            return Err(bad("bad extent header"));
        }
        let (entries, depth) = (usize::from(u16_at(node, 2)), u16_at(node, 6));
        if depth > depth_left || 12 + entries * 12 > node.len() {
            return Err(bad("corrupt extent tree"));
        }
        for e in node[12..12 + entries * 12].as_chunks::<12>().0 {
            *budget = budget.checked_sub(1).ok_or_else(|| {
                // Not corruption: a tree this reader just won't follow ([`Reader::shared_with_another`] refuses it).
                Error::new(ErrorKind::FileTooLarge, "the extent tree has more runs than the file has blocks")
            })?;
            if depth == 0 {
                // In order, not overlapping the run before, and inside the bytes read, as the
                // kernel checks a leaf. An unwritten extent reads as zeroes (physical 0).
                let next = out.last().map_or(0, |&(l, _, n)| l + n);
                let (logical, raw_len, start_hi, start_lo) = (u32_at(e, 0), u16_at(e, 4), u16_at(e, 6), u32_at(e, 8));
                match leaf_run(next, logical, raw_len, start_hi, start_lo, self.len / self.block) {
                    LeafRun::Run { logical, physical, len } => out.push((logical, physical, len)),
                    LeafRun::Corrupt => {
                        // Still counted by `shared_with_another`, which keeps the runs read
                        // before a fault: a block this entry names can't be ruled out.
                        let start = if extent_unwritten(raw_len) { 0 } else { extent_start(start_hi, start_lo) };
                        out.push((u64::from(logical), start, extent_len(raw_len)));
                        return Err(bad("corrupt extent: empty, out of order or past the filesystem"));
                    }
                }
            } else {
                let leaf = (u64::from(u16_at(e, 8)) << 32) | u64::from(u32_at(e, 4));
                self.extents(&self.read_block(leaf)?, depth - 1, budget, out)?;
            }
        }
        Ok(())
    }

    /// The runs and index nodes a file of `size` bytes may have: one per block, and some slack.
    fn extent_budget(&self, size: u64) -> u64 {
        size.div_ceil(self.block) + EXTENT_SLACK
    }

    fn contents(&self, inode: &Inode) -> io::Result<Vec<u8>> {
        self.contents_up_to(inode, MAX_FILE)
    }

    fn contents_up_to(&self, inode: &Inode, limit: u64) -> io::Result<Vec<u8>> {
        if inode.size > limit {
            return Err(bad(format!("{} bytes is more than the {limit} this reads", inode.size)));
        }
        let size = inode.size as usize;
        if inode.flags & INLINE_DATA_FL != 0 {
            // The first 60 bytes live in i_block; more would be in an extended attribute.
            if size > inode.i_block.len() {
                return Err(bad("inline data beyond the inode's 60 bytes is not read"));
            }
            return Ok(inode.i_block[..size].to_vec());
        }
        if inode.flags & EXTENTS_FL == 0 {
            return Err(bad("a block-mapped (ext2/3-style) file is not read; Android's images use extents"));
        }
        let mut runs = Vec::new();
        self.extents(&inode.i_block, MAX_DEPTH, &mut self.extent_budget(inode.size), &mut runs)?;
        let mut out = vec![0u8; size];
        for (logical, physical, len) in runs {
            for i in 0..len {
                let at = (logical + i).saturating_mul(self.block);
                if at >= size as u64 {
                    break;
                }
                let end = (at + self.block).min(size as u64) as usize;
                if physical != 0 {
                    let mut b = vec![0u8; end - at as usize];
                    self.read_at((physical + i).checked_mul(self.block).ok_or_else(|| bad("extent overflows"))?, &mut b)?;
                    out[at as usize..end].copy_from_slice(&b);
                }
            }
        }
        Ok(out)
    }

    /// The (name, inode) entries of directory inode `ino`.
    fn entries(&self, ino: u32) -> io::Result<Vec<(Vec<u8>, u32)>> {
        let inode = self.inode(ino)?;
        if inode.mode & S_IFMT != S_IFDIR {
            return Err(Error::new(ErrorKind::NotADirectory, format!("inode {ino} is not a directory")));
        }
        let data = self.contents(&inode)?;
        // Inline directories start with the parent's inode number, then entries.
        let (mut off, data) = if inode.flags & INLINE_DATA_FL != 0 { (4, data) } else { (0, data) };
        let mut out = Vec::new();
        while off + 8 <= data.len() {
            let (child, rec_len, name_len) = (u32_at(&data, off), usize::from(u16_at(&data, off + 4)), usize::from(data[off + 6]));
            if rec_len < 8 || off + rec_len > data.len() || 8 + name_len > rec_len {
                return Err(bad(format!("corrupt directory entry in inode {ino} at {off}")));
            }
            if child != 0 {
                out.push((data[off + 8..off + 8 + name_len].to_vec(), child));
            }
            off += rec_len;
        }
        Ok(out)
    }

    fn lookup(&self, path: &str) -> io::Result<u32> {
        let mut ino = ROOT_INO;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            ino = self
                .entries(ino)?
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
            .entries(self.lookup(path)?)?
            .into_iter()
            .map(|(n, _)| String::from_utf8_lossy(&n).into_owned())
            .filter(|n| n != "." && n != "..")
            .collect();
        names.sort();
        Ok(names)
    }

    /// The contents of regular file `path` (absolute, `/`-separated; symbolic links aren't followed).
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.contents(&self.regular(path)?)
    }

    /// [`Reader::read`] for a file that may be larger than [`MAX_FILE`], up to `limit` bytes.
    pub fn read_up_to(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        self.contents_up_to(&self.regular(path)?, limit)
    }

    /// Where `len` bytes of regular file `path` from byte `at` lie in the filesystem: (offset from
    /// the filesystem's start, length) runs, one per block they touch, in file order. A caller
    /// that changes a file in place writes there. Bytes in inline data, in an unwritten extent, in
    /// a hole or past the file's end have no place of their own and are an error.
    ///
    /// A block that another inode also maps (ext4's `shared_blocks`) is an error too: a write
    /// there would change a second file.
    pub fn byte_runs(&self, path: &str, at: u64, len: u64) -> io::Result<Vec<(u64, u64)>> {
        Ok(self.byte_runs_of(path, &[(at, len)])?.concat())
    }

    /// [`Reader::byte_runs`] for each (byte, length) of `ranges`, in their order. Whether another inode maps one of the blocks
    /// takes a look at every inode, which is done once for all of them.
    pub fn byte_runs_of(&self, path: &str, ranges: &[(u64, u64)]) -> io::Result<Vec<Vec<(u64, u64)>>> {
        let ino = self.lookup(path)?;
        let inode = self.regular_inode(path, ino)?;
        if inode.flags & EXTENTS_FL == 0 || inode.flags & INLINE_DATA_FL != 0 {
            return Err(bad(format!("{path} keeps its data inline or block-mapped, not in extents")));
        }
        let mut runs = Vec::new();
        self.extents(&inode.i_block, MAX_DEPTH, &mut self.extent_budget(inode.size), &mut runs)?;
        let mut all = Vec::with_capacity(ranges.len());
        for &(at, len) in ranges {
            let end = at
                .checked_add(len)
                .filter(|&e| e <= inode.size)
                .ok_or_else(|| bad(format!("{path}: bytes {at}+{len} are past its end")))?;
            let mut out = Vec::new();
            let mut pos = at;
            while pos < end {
                let n = pos / self.block;
                let (logical, physical, _) = runs
                    .iter()
                    .find(|(logical, physical, count)| *physical != 0 && (*logical..logical + count).contains(&n))
                    .ok_or_else(|| bad(format!("{path}: byte {pos} is in a hole or an unwritten extent")))?;
                let take = (self.block - pos % self.block).min(end - pos);
                let off = (physical + (n - logical))
                    .checked_mul(self.block)
                    .and_then(|b| b.checked_add(pos % self.block))
                    .filter(|o| o.checked_add(take).is_some_and(|e| e <= self.len))
                    .ok_or_else(|| bad(format!("{path}: byte {pos} maps past the filesystem's end")))?;
                out.push((off, take));
                pos += take;
            }
            all.push(out);
        }
        let blocks: Vec<(u64, u64)> = all.iter().flatten().map(|(off, n)| (off / self.block, (off + n - 1) / self.block)).collect();
        if self.shared_with_another(ino, &blocks)? {
            return Err(bad(format!("{path}: a block it would change is also mapped by another file")));
        }
        Ok(all)
    }

    /// Whether any in-use inode but `ino` maps a block in `blocks` (inclusive ranges). An inode
    /// whose extent tree is malformed is skipped past the runs read before the fault.
    fn shared_with_another(&self, ino: u32, blocks: &[(u64, u64)]) -> io::Result<bool> {
        for other in (1..=self.inodes.min(u64::from(u32::MAX)) as u32).filter(|&o| o != ino) {
            let inode = self.inode(other)?;
            if inode.links == 0 || inode.flags & EXTENTS_FL == 0 || inode.flags & INLINE_DATA_FL != 0 {
                continue;
            }
            let mut runs = Vec::new();
            // A corrupt tree (`InvalidData`) maps nothing the kernel would follow either, so only
            // the runs read before the failure can share a block: those still count. Any other
            // failure (the device, or a valid tree over this reader's run limit) leaves the
            // inode's blocks unknown, and refuses.
            if let Err(e) = self.extents(&inode.i_block, MAX_DEPTH, &mut self.extent_budget(inode.size), &mut runs)
                && e.kind() != ErrorKind::InvalidData
            {
                return Err(bad(format!("inode {other}: {e}; its blocks can't be ruled out as the file's")));
            }
            for (_, physical, count) in runs.into_iter().filter(|r| r.1 != 0) {
                let last = physical.saturating_add(count.max(1) - 1);
                if blocks.iter().any(|&(a, b)| a <= last && physical <= b) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Everything in the filesystem, each directory before what it holds, starting with the root.
    /// Devices, sockets and pipes are an error (no Android image has one), and so is a directory
    /// reached twice.
    pub fn tree(&self) -> io::Result<Vec<Entry>> {
        let mut out = vec![self.entry(Vec::new(), ROOT_INO)?];
        let mut dirs = std::collections::HashSet::from([ROOT_INO]);
        let mut next = 0;
        while next < out.len() {
            if out[next].kind == Kind::Dir {
                let parent = out[next].path.clone();
                for (name, ino) in self.entries(out[next].ino)? {
                    if name == b"." || name == b".." {
                        continue;
                    }
                    if name.is_empty() || name.iter().any(|b| matches!(b, b'/' | 0)) {
                        return Err(bad(format!("a file name in inode {} is not one", out[next].ino)));
                    }
                    let mut path = parent.clone();
                    path.push(name);
                    let entry = self.entry(path, ino)?;
                    if entry.kind == Kind::Dir && !dirs.insert(ino) {
                        return Err(bad(format!("directory inode {ino} is in two places")));
                    }
                    if out.len() == MAX_ENTRIES {
                        return Err(bad(format!("more than {MAX_ENTRIES} files")));
                    }
                    out.push(entry);
                }
            }
            next += 1;
        }
        Ok(out)
    }

    fn entry(&self, path: Vec<Vec<u8>>, ino: u32) -> io::Result<Entry> {
        let inode = self.inode(ino)?;
        let kind = match inode.mode & S_IFMT {
            S_IFDIR => Kind::Dir,
            S_IFREG => Kind::File(inode.size),
            // A short target lies where the block map would.
            S_IFLNK if inode.flags & (EXTENTS_FL | INLINE_DATA_FL) == 0 && inode.size < inode.i_block.len() as u64 => {
                Kind::Link(inode.i_block[..inode.size as usize].to_vec())
            }
            S_IFLNK => Kind::Link(self.contents_up_to(&inode, MAX_LINK)?),
            other => return Err(bad(format!("inode {ino} is neither a file, a directory nor a link (type {other:o})"))),
        };
        Ok(Entry { path, kind, mode: inode.mode & 0o7777, uid: inode.uid, gid: inode.gid, ino })
    }

    /// Writes the contents of `entry`, a regular file from [`Reader::tree`] of any size, into the
    /// empty file `out`. What the filesystem doesn't store (holes, unwritten extents) stays a hole.
    pub fn copy_to(&self, entry: &Entry, out: &File) -> io::Result<()> {
        let inode = self.inode(entry.ino)?;
        if inode.mode & S_IFMT != S_IFREG {
            return Err(bad(format!("inode {} is not a regular file", entry.ino)));
        }
        if inode.flags & INLINE_DATA_FL != 0 {
            return out.write_all_at(&self.contents(&inode)?, 0);
        }
        if inode.flags & EXTENTS_FL == 0 {
            return Err(bad("a block-mapped (ext2/3-style) file is not read; Android's images use extents"));
        }
        let mut runs = Vec::new();
        self.extents(&inode.i_block, MAX_DEPTH, &mut self.extent_budget(inode.size), &mut runs)?;
        out.set_len(inode.size)?;
        let mut buf = vec![0u8; COPY as usize];
        for (logical, physical, len) in runs.into_iter().filter(|r| r.1 != 0) {
            let overflows = || bad("extent overflows");
            let mut to = logical.checked_mul(self.block).ok_or_else(overflows)?;
            let mut from = physical.checked_mul(self.block).ok_or_else(overflows)?;
            let end = len.checked_mul(self.block).and_then(|n| n.checked_add(to)).ok_or_else(overflows)?.min(inode.size);
            while to < end {
                let n = (end - to).min(COPY);
                let part = &mut buf[..n as usize];
                self.read_at(from, part)?;
                out.write_all_at(part, to)?;
                (to, from) = (to + n, from + n);
            }
        }
        Ok(())
    }

    fn regular(&self, path: &str) -> io::Result<Inode> {
        self.regular_inode(path, self.lookup(path)?)
    }

    fn regular_inode(&self, path: &str, ino: u32) -> io::Result<Inode> {
        let inode = self.inode(ino)?;
        if inode.mode & S_IFMT != S_IFREG {
            return Err(bad(format!("{path} is not a regular file")));
        }
        Ok(inode)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{BS, INODE_SIZE, dirent, format, inode, put16, put32};

    pub(crate) const SIZE: u64 = 32 << 20;

    pub(crate) fn image(tag: &str) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("emu-ext4-read-{tag}-{}", std::process::id()));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path).expect("image");
        format(&file, SIZE, "test", [7; 16]).expect("format");
        (path, file)
    }

    /// Where inode `ino` sits in a fresh image (group 0's table).
    fn inode_offset(file: &File, ino: u32) -> u64 {
        let r = Reader::open(file, 0, SIZE).expect("open");
        let mut desc = [0u8; 32];
        file.read_exact_at(&mut desc, r.gdt * BS).expect("gdt");
        u64::from(u32_at(&desc, 8)) * BS + u64::from(ino - 1) * INODE_SIZE
    }

    /// Adds `etc/` (inode 12) to the root and `etc/plat.cil` (inode 13) with `data` across two
    /// extents, in the image's last blocks (nothing a fresh image uses).
    pub(crate) fn add_file(file: &File, data: &[u8], tree: bool) {
        let last = SIZE / BS - 1;
        let (dir_block, leaf_block) = (last - 10, last - 9);
        let half = (data.len() as u64).div_ceil(BS).div_ceil(2);
        let blocks = (data.len() as u64).div_ceil(BS);
        let (first, second) = ((last - 8, half), (last - 8 + half + 1, blocks - half));
        // The file's blocks: two runs with a gap between them on disk.
        for (n, chunk) in data.chunks(BS as usize).enumerate() {
            let n = n as u64;
            let block = if n < half { first.0 + n } else { second.0 + n - half };
            file.write_all_at(chunk, block * BS).expect("data");
        }
        let mut file_inode = inode(0o100644, 1, data.len() as u64, &[first, second], 0).expect("inode");
        if tree {
            // The same two runs one level down: the inode holds an index to a leaf block.
            let mut leaf = vec![0u8; BS as usize];
            leaf[..12].copy_from_slice(&file_inode[0x28..0x34]);
            put16(&mut leaf, 4, 340);
            leaf[12..36].copy_from_slice(&file_inode[0x34..0x4C]);
            file.write_all_at(&leaf, leaf_block * BS).expect("leaf");
            put16(&mut file_inode, 0x2A, 1);
            put16(&mut file_inode, 0x2E, 1); // depth
            file_inode[0x34..0x64].fill(0);
            put32(&mut file_inode, 0x38, leaf_block as u32);
        }
        file.write_all_at(&file_inode, inode_offset(file, 13)).expect("file inode");
        let mut dir = vec![0u8; BS as usize];
        let off = dirent(&mut dir, 0, 12, 12, b".");
        let off = dirent(&mut dir, off, 2, 12, b"..");
        dirent(&mut dir, off, 13, (BS as usize - off) as u16, b"plat.cil");
        file.write_all_at(&dir, dir_block * BS).expect("dir");
        let dir_inode = inode(0o040755, 2, BS, &[(dir_block, 1)], 0).expect("dir inode");
        file.write_all_at(&dir_inode, inode_offset(file, 12)).expect("dir inode");
        // Root: shorten lost+found's entry and add etc after it.
        let r = Reader::open(file, 0, SIZE).expect("open");
        let root = r.inode(2).expect("root");
        let mut runs = Vec::new();
        r.extents(&root.i_block, MAX_DEPTH, &mut r.extent_budget(root.size), &mut runs).expect("root extents");
        let mut block = r.read_block(runs[0].1).expect("root block");
        put16(&mut block, 24 + 4, 20); // lost+found's rec_len
        dirent(&mut block, 44, 12, (BS - 44) as u16, b"etc");
        file.write_all_at(&block, runs[0].1 * BS).expect("root");
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn a_fresh_image_lists_lost_and_found() {
        let (path, file) = image("fresh");
        let r = Reader::open(&file, 0, SIZE).expect("open");
        assert_eq!(r.list("/").expect("root"), vec!["lost+found"]);
        assert!(r.list("/lost+found").expect("lpf").is_empty());
        let err = r.read("/lost+found").expect_err("a directory");
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert_eq!(r.read("/nope").expect_err("missing").kind(), ErrorKind::NotFound);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_file_across_two_extents_reads_back_whole() {
        let (path, file) = image("extents");
        let data = sample(5 * BS as usize + 123);
        add_file(&file, &data, false);
        let r = Reader::open(&file, 0, SIZE).expect("open");
        assert_eq!(r.list("/").expect("root"), vec!["etc", "lost+found"]);
        assert_eq!(r.list("/etc").expect("etc"), vec!["plat.cil"]);
        assert_eq!(r.read("/etc/plat.cil").expect("read"), data);
        assert_eq!(r.read("etc//plat.cil").expect("relative, doubled slash"), data);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn byte_runs_refuse_a_block_another_inode_also_maps() {
        let (path, file) = image("shared");
        let data = sample(5 * BS as usize + 123);
        add_file(&file, &data, false);
        let r = Reader::open(&file, 0, SIZE).expect("open");
        assert!(r.byte_runs("/etc/plat.cil", 0, 10).is_ok(), "alone, its blocks are its own");
        // Inode 14 maps the same two runs as inode 13, as a `shared_blocks` filesystem may.
        let half = (data.len() as u64).div_ceil(BS).div_ceil(2);
        let last = SIZE / BS - 1;
        let twin = inode(0o100644, 1, data.len() as u64, &[(last - 8, half), (last - 8 + half + 1, 6 - half)], 0).expect("inode");
        file.write_all_at(&twin, inode_offset(&file, 14)).expect("twin");
        let err = r.byte_runs("/etc/plat.cil", 0, 10).expect_err("shared");
        assert!(r.byte_runs_of("/etc/plat.cil", &[(0, 10)]).is_err(), "by the other call too");
        assert!(err.to_string().contains("another file"), "{err}");
        // A link count of 0 is a deleted inode, whose stale extents don't count.
        let mut gone = twin;
        put16(&mut gone, 0x1A, 0);
        file.write_all_at(&gone, inode_offset(&file, 14)).expect("gone");
        assert!(r.byte_runs("/etc/plat.cil", 0, 10).is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn byte_runs_skip_an_unrelated_inode_with_a_malformed_extent_tree() {
        let (path, file) = image("malformed");
        let data = sample(5 * BS as usize + 123);
        add_file(&file, &data, false);
        let r = Reader::open(&file, 0, SIZE).expect("open");
        // Inode 14: a header claiming more entries than the 60 bytes hold.
        let mut bad_inode = inode(0o100644, 1, BS, &[(100, 1)], 0).expect("inode");
        put16(&mut bad_inode, 0x2A, 200);
        file.write_all_at(&bad_inode, inode_offset(&file, 14)).expect("bad");
        assert!(r.byte_runs("/etc/plat.cil", 0, 10).is_ok(), "unparsable and unrelated: skipped");
        let _ = std::fs::remove_file(path);
    }

    /// Times the shared-block scan on an image sized like an API 35 vendor partition: 400 MiB
    /// with 4000 files, each one extent. `cargo test -p emu-ext4 --release -- --ignored --nocapture scan_time`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn scan_time_on_a_vendor_sized_image() {
        const FILES: u32 = 4000;
        let path = std::env::temp_dir().join(format!("emu-ext4-scan-{}", std::process::id()));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path).expect("image");
        let size = 400u64 << 20;
        format(&file, size, "vendor", [7; 16]).expect("format");
        let r = Reader::open(&file, 0, size).expect("open");
        let ipg = r.inodes_per_group;
        let mut desc = [0u8; 32];
        file.read_exact_at(&mut desc, r.gdt * BS).expect("gdt");
        let table = u64::from(u32_at(&desc, 8)) * BS;
        assert!(u64::from(FILES + 20) <= ipg, "all in group 0");
        let first = size / BS / 2;
        for i in 0..FILES {
            let ino = 20 + i;
            let rec = inode(0o100644, 1, BS, &[(first + u64::from(i), 1)], 0).expect("inode");
            file.write_all_at(&rec, table + u64::from(ino - 1) * INODE_SIZE).expect("write");
        }
        let blocks = [(first - 5, first - 5)];
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            assert!(!r.shared_with_another(20, &blocks).expect("scan"));
            times.push(t.elapsed());
        }
        times.sort();
        println!("shared-block scan: {} inodes, {} files, median {:?} of 5 ({times:?})", r.inodes, FILES, times[2]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn byte_runs_refuse_when_another_inode_is_over_the_run_limit() {
        let (path, file) = image("overlimit");
        add_file(&file, &sample(3 * BS as usize), true);
        let last = SIZE / BS - 1;
        let (index_block, leaf_block) = (last - 12, last - 9);
        let mut index = vec![0u8; BS as usize];
        put16(&mut index, 0, 0xF30A);
        put16(&mut index, 2, 340);
        put16(&mut index, 4, 340);
        put16(&mut index, 6, 1);
        for i in 0..340 {
            put32(&mut index, 12 + i * 12 + 4, leaf_block as u32);
        }
        point_at_empty_leaf(&file, &mut index, index_block, last - 14);
        // Inode 14 is a well-formed tree with more runs than a 3-block file may have: its blocks
        // are unknown to the scan, so the fix must not go ahead.
        let mut other = vec![0u8; INODE_SIZE as usize];
        file.read_exact_at(&mut other, inode_offset(&file, 13)).expect("inode 13");
        put16(&mut other, 0x2A, 4);
        put16(&mut other, 0x2E, 2);
        for i in 0..4 {
            put32(&mut other, 0x28 + 12 + i * 12 + 4, index_block as u32);
        }
        file.write_all_at(&other, inode_offset(&file, 14)).expect("inode 14");
        let r = Reader::open(&file, 0, SIZE).expect("open");
        let err = r.byte_runs("/etc/plat.cil", 0, 10).expect_err("over the limit");
        assert!(err.to_string().contains("inode 14") && err.to_string().contains("ruled out"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn byte_runs_say_where_a_files_bytes_are_one_block_at_a_time() {
        let (path, file) = image("runs");
        let data = sample(5 * BS as usize + 123);
        add_file(&file, &data, true);
        let r = Reader::open(&file, 0, SIZE).expect("open");
        let read_runs = |at: u64, len: u64| -> Vec<u8> {
            let mut out = Vec::new();
            for (off, n) in r.byte_runs("/etc/plat.cil", at, len).expect("runs") {
                let mut b = vec![0u8; n as usize];
                file.read_exact_at(&mut b, off).expect("read");
                out.extend(b);
            }
            out
        };
        // Within one block, across the gap between the two extents, and up to the last byte.
        assert_eq!(read_runs(10, 20), data[10..30]);
        let (at, len) = (2 * BS + 100, 2 * BS);
        assert_eq!(r.byte_runs("/etc/plat.cil", at, len).expect("runs").len(), 3, "a run per block touched");
        assert_eq!(read_runs(at, len), data[at as usize..(at + len) as usize]);
        assert_eq!(read_runs(data.len() as u64 - 3, 3), data[data.len() - 3..]);
        let two = r.byte_runs_of("/etc/plat.cil", &[(at, len), (0, 1)]).expect("runs of both");
        assert_eq!(two, [r.byte_runs("/etc/plat.cil", at, len).expect("runs"), r.byte_runs("/etc/plat.cil", 0, 1).expect("runs")]);
        assert!(r.byte_runs_of("/etc/plat.cil", &[(0, 1), (data.len() as u64, 1)]).is_err(), "one past the end");
        let past = r.byte_runs("/etc/plat.cil", data.len() as u64 - 3, 4).expect_err("past the end");
        assert!(past.to_string().contains("past its end"), "{past}");
        assert!(r.byte_runs("/etc", 0, 1).is_err(), "a directory");
        assert_eq!(r.byte_runs("/etc/nope", 0, 1).expect_err("missing").kind(), ErrorKind::NotFound);
        let _ = std::fs::remove_file(path);
    }

    /// Adds entries `(name, inode number)` to `etc` after [`add_file`], in its last entry's slack.
    fn add_to_etc(file: &File, names: &[(&[u8], u32)]) {
        let dir_block = SIZE / BS - 1 - 10;
        let mut dir = vec![0u8; BS as usize];
        file.read_exact_at(&mut dir, dir_block * BS).expect("etc");
        put16(&mut dir, 24 + 4, 16); // plat.cil's rec_len
        let mut off = 40;
        for (i, (name, ino)) in names.iter().enumerate() {
            let len = if i + 1 == names.len() { BS as usize - off } else { (8 + name.len()).next_multiple_of(4) };
            off = dirent(&mut dir, off, *ino, len as u16, name);
        }
        file.write_all_at(&dir, dir_block * BS).expect("etc");
    }

    #[test]
    fn a_tree_lists_modes_owners_and_links_and_copies_files() {
        let (path, file) = image("tree-of");
        let data = sample(5 * BS as usize + 123);
        add_file(&file, &data, true);
        // plat.cil: setuid, owned by ids whose high halves are set.
        let mut own = vec![0u8; INODE_SIZE as usize];
        file.read_exact_at(&mut own, inode_offset(&file, 13)).expect("inode 13");
        put16(&mut own, 0, 0o104755);
        for (at, v) in [(0x02, 1000), (0x18, 2000), (0x78, 1), (0x7A, 2)] {
            put16(&mut own, at, v);
        }
        file.write_all_at(&own, inode_offset(&file, 13)).expect("inode 13");
        // A short link's target is in the inode, a long one's in a block.
        let mut short = inode(0o120777, 1, 8, &[], 0).expect("inode");
        put32(&mut short, 0x20, 0);
        short[0x28..0x64].fill(0);
        short[0x28..0x30].copy_from_slice(b"plat.cil");
        file.write_all_at(&short, inode_offset(&file, 14)).expect("short");
        let long_block = SIZE / BS - 1 - 20;
        file.write_all_at(&[b'a'; 100], long_block * BS).expect("target");
        let long = inode(0o120777, 1, 100, &[(long_block, 1)], 0).expect("inode");
        file.write_all_at(&long, inode_offset(&file, 15)).expect("long");
        add_to_etc(&file, &[(b"short", 14), (b"long", 15)]);

        let r = Reader::open(&file, 0, SIZE).expect("open");
        let tree = r.tree().expect("tree");
        let find = |p: &[&[u8]]| tree.iter().position(|e| e.path == p).expect("listed");
        let at = find(&[b"etc", b"plat.cil"]);
        assert!(find(&[]) == 0 && find(&[b"etc"]) < at, "a directory before what it holds");
        assert_eq!(tree.len(), 6, "with lost+found: {tree:?}");
        let e = &tree[at];
        assert_eq!((&e.kind, e.mode, e.uid, e.gid), (&Kind::File(data.len() as u64), 0o4755, 0x1_0000 + 1000, 0x2_0000 + 2000));
        assert_eq!(tree[find(&[b"etc"])].mode, 0o755);
        assert_eq!(tree[find(&[b"etc", b"short"])].kind, Kind::Link(b"plat.cil".to_vec()));
        assert_eq!(tree[find(&[b"etc", b"long"])].kind, Kind::Link(vec![b'a'; 100]));

        let to = path.with_extension("copy");
        let out = File::options().read(true).write(true).create(true).truncate(true).open(&to).expect("copy");
        r.copy_to(e, &out).expect("copy");
        assert_eq!(std::fs::read(&to).expect("read"), data);
        assert!(r.copy_to(&tree[0], &out).is_err(), "a directory");
        for p in [path, to] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn a_tree_refuses_a_loop_and_names_that_would_leave_it() {
        for (names, why) in
            [(&[(&b"again"[..], 12)][..], "two places"), (&[(&b"a/b"[..], 13)][..], "not one"), (&[(&b"a\0"[..], 13)][..], "not one")]
        {
            let (path, file) = image("bad-tree");
            add_file(&file, b"x", false);
            add_to_etc(&file, names);
            let err = Reader::open(&file, 0, SIZE).expect("open").tree().expect_err("refused");
            assert!(err.to_string().contains(why), "{err}");
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn a_file_behind_an_extent_index_reads_back_whole() {
        let (path, file) = image("tree");
        let data = sample(3 * BS as usize);
        add_file(&file, &data, true);
        assert_eq!(Reader::open(&file, 0, SIZE).expect("open").read("/etc/plat.cil").expect("read"), data);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn read_up_to_holds_a_file_to_the_callers_limit() {
        let (path, file) = image("limit");
        let data = sample(BS as usize + 1);
        add_file(&file, &data, false);
        let r = Reader::open(&file, 0, SIZE).expect("open");
        assert_eq!(r.read_up_to("/etc/plat.cil", BS + 1).expect("read"), data);
        let over = r.read_up_to("/etc/plat.cil", BS).expect_err("over");
        assert!(over.to_string().contains("more than"), "{over}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_filesystem_inside_a_bigger_file_is_read_at_its_offset() {
        let (path, file) = image("offset");
        let data = sample(BS as usize + 1);
        add_file(&file, &data, false);
        let mut whole = vec![0u8; SIZE as usize];
        file.read_exact_at(&mut whole, 0).expect("copy");
        let outer_path = std::env::temp_dir().join(format!("emu-ext4-read-outer-{}", std::process::id()));
        let outer = File::options().read(true).write(true).create(true).truncate(true).open(&outer_path).expect("outer");
        outer.write_all_at(&whole, 1 << 20).expect("write");
        assert_eq!(Reader::open(&outer, 1 << 20, SIZE).expect("open").read("/etc/plat.cil").expect("read"), data);
        assert!(Reader::open(&outer, 0, SIZE).is_err(), "no superblock at the start");
        let _ = (std::fs::remove_file(path), std::fs::remove_file(outer_path));
    }

    #[test]
    fn damage_is_an_error_not_a_panic_or_a_huge_allocation() {
        let (path, file) = image("damage");
        add_file(&file, &sample(100), false);
        // A size beyond MAX_FILE.
        let at = inode_offset(&file, 13);
        file.write_all_at(&u32::MAX.to_le_bytes(), at + 0x6C).expect("size");
        let r = Reader::open(&file, 0, SIZE).expect("open");
        assert!(r.read("/etc/plat.cil").expect_err("too big").to_string().contains("more than"));
        // An extent past the end of the filesystem.
        file.write_all_at(&0u32.to_le_bytes(), at + 0x6C).expect("size");
        file.write_all_at(&0x00FF_FFFFu32.to_le_bytes(), at + 0x34 + 8).expect("extent");
        assert!(r.read("/etc/plat.cil").expect_err("past the end").to_string().contains("past"));
        // A block-mapped file.
        file.write_all_at(&0u32.to_le_bytes(), at + 0x20).expect("flags");
        assert!(r.read("/etc/plat.cil").expect_err("block map").to_string().contains("block-mapped"));
        // Too short to be ext4, and not ext4.
        assert!(Reader::open(&file, 0, 1024).is_err());
        assert!(Reader::open(&file, 4096, SIZE - 4096).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_extent_past_the_filesystem_is_refused() {
        let (path, file) = image("pastend");
        add_file(&file, &sample(3 * BS as usize), true);
        // The file's tree is an index in the inode over one leaf block.
        let mut root = [0u8; 60];
        file.read_exact_at(&mut root, inode_offset(&file, 13) + 0x28).expect("i_block");
        let leaf_at = u64::from(u32::from_le_bytes([root[16], root[17], root[18], root[19]])) * BS;
        let mut leaf = vec![0u8; BS as usize];
        file.read_exact_at(&mut leaf, leaf_at).expect("leaf");
        // The first run (two blocks) from the filesystem's last block: one past its end.
        put32(&mut leaf, 12 + 8, (SIZE / BS - 1) as u32);
        file.write_all_at(&leaf, leaf_at).expect("leaf");
        let err = Reader::open(&file, 0, SIZE).expect("open").read("/etc/plat.cil").expect_err("past the end");
        assert!(err.to_string().contains("past the filesystem"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    /// Writes an empty extent leaf at block `empty` and points every entry of the depth-1 `index`
    /// (written at `index_block`) at it: a fan-out that maps nothing, so only the run budget ends it.
    fn point_at_empty_leaf(file: &File, index: &mut [u8], index_block: u64, empty: u64) {
        let mut leaf = vec![0u8; BS as usize];
        put16(&mut leaf, 0, 0xF30A);
        put16(&mut leaf, 4, 340);
        file.write_all_at(&leaf, empty * BS).expect("empty leaf");
        for i in 0..340 {
            put32(index, 12 + i * 12 + 4, empty as u32);
        }
        file.write_all_at(index, index_block * BS).expect("index");
    }

    #[test]
    fn index_entries_that_all_point_at_one_block_are_refused() {
        let (path, file) = image("fanout");
        let data = sample(3 * BS as usize);
        add_file(&file, &data, true);
        // The inode's index (depth 2) holds 4 entries, each pointing at one depth-1 index block
        // whose 340 entries all point at the file's leaf: 2720 runs for a 3-block file.
        let last = SIZE / BS - 1;
        let (index_block, leaf_block) = (last - 12, last - 9);
        let mut index = vec![0u8; BS as usize];
        put16(&mut index, 0, 0xF30A);
        put16(&mut index, 2, 340);
        put16(&mut index, 4, 340);
        put16(&mut index, 6, 1);
        for i in 0..340 {
            put32(&mut index, 12 + i * 12 + 4, leaf_block as u32);
        }
        file.write_all_at(&index, index_block * BS).expect("index");
        let at = inode_offset(&file, 13);
        let mut root = [0u8; 60];
        file.read_exact_at(&mut root, at + 0x28).expect("i_block");
        put16(&mut root, 2, 4);
        put16(&mut root, 6, 2);
        for i in 0..4 {
            put32(&mut root, 12 + i * 12 + 4, index_block as u32);
        }
        file.write_all_at(&root, at + 0x28).expect("i_block");
        // The leaf's second visit repeats logical blocks the first one mapped: refused as overlapping.
        let err = Reader::open(&file, 0, SIZE).expect("open").read("/etc/plat.cil").expect_err("fan-out");
        assert!(err.to_string().contains("out of order"), "{err}");
        // Pointed at an empty leaf instead, nothing overlaps, and the run budget stops the walk.
        point_at_empty_leaf(&file, &mut index, index_block, last - 14);
        let err = Reader::open(&file, 0, SIZE).expect("open").read("/etc/plat.cil").expect_err("fan-out");
        assert!(err.to_string().contains("more runs than the file has blocks"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_inode_table_past_u64_is_an_error_not_an_overflow() {
        let (path, file) = image("table");
        // A 64-bit filesystem whose group 0 puts its inode table at block 0xFFFF_FFFF_0000_0000+.
        let mut sb = [0u8; 1024];
        file.read_exact_at(&mut sb, SUPERBLOCK).expect("sb");
        let incompat = u32_at(&sb, 0x60) | INCOMPAT_64BIT;
        put32(&mut sb, 0x60, incompat);
        put16(&mut sb, 0xFE, 64);
        file.write_all_at(&sb, SUPERBLOCK).expect("sb");
        let r = Reader::open(&file, 0, SIZE).expect("open");
        file.write_all_at(&u32::MAX.to_le_bytes(), r.gdt * BS + 0x28).expect("table hi");
        let err = r.list("/").expect_err("overflow");
        assert!(err.to_string().contains("overflows"), "{err}");
        let _ = std::fs::remove_file(path);
    }
}
