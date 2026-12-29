//! Adding a file to an existing EROFS filesystem without writing it: the edit is a set of whole
//! blocks ([`Editor::writes`]) the caller lays over the image, as emu lays a CA over its in-memory
//! copy of a Play Store image's read-only `system` partition (#2279). The image file is only read.
//!
//! EROFS has no free-space map to allocate from: the filesystem is exactly its `blocks`. New
//! blocks go in a range past them that the caller says is unused ([`Editor::open`]'s `free`; in
//! an Android logical partition, the zeros between the AVB footer's vbmeta and the footer), and
//! each is checked to read as zeros before it is taken. The superblock's `blocks` grows to cover
//! them, and its checksum (`SB_CHKSUM`) is computed again.
//!
//! A new file is a new inode in a block of its own (EROFS addresses an inode by its offset from
//! the metadata area, so any block past it will do): its header and extended attributes (the
//! SELinux label, often a shared one) copied from a regular file already in the directory (or the
//! directory's own, mode 0644), and its data inline after them when it fits, else in blocks of
//! its own. The directory gets all of its entries again, sorted as EROFS's lookup requires, in new
//! blocks, and its inode (left where it is) points at them (`FLAT_PLAIN`).
//!
//! A file is replaced the same way ([`Editor::replace_file`]), as a compressed one can't be changed where it is: the new inode
//! takes the old one's header and label, and the directory's entry points at it.
//!
//! What is supported is what Android's images are: 4–64 KiB blocks, compact and extended inodes,
//! shared and inline extended attributes, uncompressed (`FLAT_PLAIN`, `FLAT_INLINE`)
//! directories. LZ4-compressed files are read (`zdata`, #2719) and take small edits where they are (#5968); chunked files can be
//! listed but not read. Features that change
//! how inodes or block addresses are laid out (48-bit addresses, or any this doesn't know) are
//! refused.

use crate::edit::crc32c;
use crate::hostfs::FileExt;
use emu_erofsmath as math;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Error, ErrorKind};
use std::ops::Range;

/// `EROFS_SUPER_MAGIC_V1`, at byte 1024.
pub const MAGIC: u32 = 0xE0F5_E1E2;
const SUPERBLOCK: usize = 1024;
const COMPAT_SB_CHKSUM: u32 = 0x1;
/// `LZ4_0PADDING`, `COMPR_CFGS`/`BIG_PCLUSTER`, `CHUNKED_FILE`, `DEVICE_TABLE`/`COMPR_HEAD2` (bit 0x8:
/// only extra devices matter, see `open`), `ZTAILPACKING`,
/// `FRAGMENTS`/`DEDUPE`, `XATTR_PREFIXES`: what changes only files this never writes.
const INCOMPAT_KNOWN: u32 = 0x7F;
/// The xattr name index of `security.*`, and the one name this copies to a new file.
const XATTR_INDEX_SECURITY: u8 = 6;
const SELINUX: &[u8] = b"selinux";
const LAYOUT_FLAT_PLAIN: u16 = 0;
const LAYOUT_FLAT_INLINE: u16 = 2;
/// `i_format`'s bits: the version (compact or extended) and the data layout.
const FORMAT_KNOWN: u16 = 0xF;
const NULL_ADDR: u32 = u32::MAX;
const FT_REG: u8 = 1;
const FT_DIR: u8 = 2;
const DIRENT: usize = 12;
const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const MAX_FILE: u64 = 64 << 20;

fn bad(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, what.into())
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, what.into())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

/// Whether the partition at `base` in `file` holds EROFS (its magic at byte 1024).
pub fn is_erofs(file: &File, base: u64) -> io::Result<bool> {
    let mut m = [0u8; 4];
    match file.read_exact_at(&mut m, base + SUPERBLOCK as u64) {
        Ok(()) => Ok(u32::from_le_bytes(m) == MAGIC),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// One inode read: where it is and what its header says.
#[derive(Clone, Debug)]
struct Inode {
    /// Byte offset in the filesystem.
    at: u64,
    format: u16,
    mode: u16,
    size: u64,
    /// `i_u`: the first data block of a flat layout.
    raw: u32,
    /// The header's length: 32 (compact) or 64 (extended).
    head: usize,
    /// The extended attributes' length after the header.
    xattrs: usize,
}

impl Inode {
    fn layout(&self) -> u16 {
        (self.format >> 1) & 7
    }
    fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }
}

/// A directory entry: name, inode number (`nid`) and file type.
type Entry = (Vec<u8>, u64, u8);

/// An EROFS filesystem being edited: reads see the edits so far.
pub struct Editor<'a> {
    file: &'a File,
    base: u64,
    len: u64,
    block: u64,
    /// The metadata area's byte offset: inode `nid` is 32 × nid past it.
    meta: u64,
    root: u64,
    /// The shared extended attributes' area's byte offset.
    xattr_area: u64,
    /// The next block a new file or directory takes, and the end of the free range.
    next: u64,
    end: u64,
    /// Where the free range began.
    first_new: u64,
    staged: BTreeMap<u64, Vec<u8>>,
    /// The superblock's incompatible features (`LZ4_0PADDING` changes how compressed files read).
    incompat: u32,
}

impl<'a> Editor<'a> {
    /// The filesystem of `len` bytes at `base` in `file`, with new blocks taken from the byte
    /// range `free` of it (rounded in to whole blocks, and never before the filesystem's end); an
    /// error when it isn't EROFS or uses a feature this can't edit through.
    pub fn open(file: &'a File, base: u64, len: u64, free: Range<u64>) -> io::Result<Editor<'a>> {
        let mut sb = vec![0u8; 128];
        file.read_exact_at(&mut sb, base + SUPERBLOCK as u64)?;
        if u32_at(&sb, 0) != MAGIC {
            return Err(bad(format!("no EROFS superblock (magic {MAGIC:#x})")));
        }
        let bits = sb[12];
        if math::block_size(bits).is_none() {
            return Err(unsupported(format!("EROFS block size 2^{bits}: 4–64 KiB are edited")));
        }
        let incompat = u32_at(&sb, 80);
        // Bit 0x8 is `DEVICE_TABLE` and `COMPR_HEAD2` both: only extra devices (which own block
        // ranges past the primary's, so new blocks would land on the wrong one) are refused.
        if u16_at(&sb, 86) != 0 {
            return Err(unsupported(format!(
                "EROFS multi-device image ({} extra devices, incompatible features {incompat:#x}): new blocks would land on the wrong device",
                u16_at(&sb, 86)
            )));
        }
        if incompat & !INCOMPAT_KNOWN != 0 {
            return Err(unsupported(format!("EROFS incompatible features {:#x}", incompat & !INCOMPAT_KNOWN)));
        }
        let blocks = u32_at(&sb, 36);
        let root = u64::from(u16_at(&sb, 14));
        let lay = math::layout(bits, blocks, u32_at(&sb, 40), u32_at(&sb, 44), len, free.start, free.end)
            .ok_or_else(|| bad(format!("EROFS of {blocks} blocks is bigger than its partition ({len} bytes)")))?;
        Ok(Editor {
            file,
            base,
            len,
            block: lay.block,
            meta: lay.meta,
            root,
            xattr_area: lay.xattr_area,
            next: lay.next,
            end: lay.end,
            first_new: lay.next,
            staged: BTreeMap::new(),
            incompat,
        })
    }

    /// Has the filesystem hold `writes` (byte offset in it, bytes), an earlier edit's: reads see them, and new blocks come after
    /// theirs. Every new block of an earlier edit has to be among them whole ([`Editor::is_new`]).
    pub fn lay(&mut self, writes: impl IntoIterator<Item = (u64, Vec<u8>)>) -> io::Result<()> {
        for (off, data) in writes {
            self.write_at(off, &data)?;
            let after = (off + data.len() as u64).div_ceil(self.block);
            if (self.first_new..self.end).contains(&(after.saturating_sub(1))) {
                self.next = self.next.max(after);
            }
        }
        Ok(())
    }

    /// Whether the block at byte `off` is one the filesystem as it came doesn't use.
    pub fn is_new(&self, off: u64) -> bool {
        (self.first_new..self.end).contains(&(off / self.block))
    }

    /// The writes that make the image hold the edits: (byte offset in the filesystem, whole
    /// blocks), the superblock's block included when anything changed.
    pub fn writes(&self) -> Vec<(u64, Vec<u8>)> {
        // The checksum is the last word on block 0, whatever else was written into it.
        let mut staged = self.staged.clone();
        if let Some(first) = staged.get_mut(&0) {
            sb_checksum(first);
        }
        staged.into_iter().map(|(b, data)| (b * self.block, data)).collect()
    }

    /// The names in the directory `path` (absolute), `.` and `..` left out.
    pub fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let dir = self.lookup(path)?;
        if !dir.is_dir() {
            return Err(Error::new(ErrorKind::NotADirectory, format!("{path} is not a directory")));
        }
        Ok(self
            .entries(&dir)?
            .into_iter()
            .filter(|(n, _, _)| n != b"." && n != b"..")
            .map(|(n, _, _)| String::from_utf8_lossy(&n).into_owned())
            .collect())
    }

    /// The contents of the regular file `path` (absolute): uncompressed, or LZ4-compressed
    /// (`zdata`).
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let ino = self.lookup(path)?;
        if ino.mode & S_IFMT != S_IFREG {
            return Err(bad(format!("{path} is not a regular file")));
        }
        self.data(&ino)
    }

    /// Where `len` bytes of the regular file `path` from byte `at` lie in the filesystem, as
    /// [`crate::read::Reader::byte_runs`] says it: (offset from the filesystem's start, length)
    /// runs in file order. A compressed file's bytes have no place of their own, which is an error,
    /// and so is a place in the superblock's block, whose checksum a write there would break. Says
    /// where the image has them: a file added here isn't in it yet.
    pub fn byte_runs(&self, path: &str, at: u64, len: u64) -> io::Result<Vec<(u64, u64)>> {
        let ino = self.lookup(path)?;
        if ino.mode & S_IFMT != S_IFREG {
            return Err(bad(format!("{path} is not a regular file")));
        }
        let end =
            at.checked_add(len).filter(|&e| e <= ino.size).ok_or_else(|| bad(format!("{path}: bytes {at}+{len} are past its end")))?;
        // The bytes in whole blocks, and where the rest is.
        let (full, tail_at) = match ino.layout() {
            LAYOUT_FLAT_PLAIN => (ino.size, 0),
            LAYOUT_FLAT_INLINE => {
                let tail = math::inline_tail(ino.at, ino.head as u64, ino.xattrs as u64, ino.size, self.block)
                    .ok_or_else(|| bad("an inline tail crosses a block"))?;
                (tail.full, tail.tail_at)
            }
            other => return Err(unsupported(format!("{path} is compressed or in chunks (EROFS data layout {other})"))),
        };
        let mut out = Vec::new();
        if at < full {
            out.push((self.data_start(&ino)? + at, end.min(full) - at));
        }
        if end > full {
            out.push((tail_at + (at.max(full) - full), end - at.max(full)));
        }
        out.retain(|r| r.1 > 0);
        for &(off, n) in &out {
            if off < self.block || math::read_range(off, n, self.len).is_none() {
                return Err(bad(format!("{path}: bytes {off}+{n} are the superblock's or past the partition")));
            }
        }
        Ok(out)
    }

    /// Adds the regular file `dir/name` holding `data`.
    pub fn add_file(&mut self, dir: &str, name: &str, data: &[u8]) -> io::Result<()> {
        if name.is_empty() || name.len() > 255 || name.contains('/') || name == "." || name == ".." {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{name:?} is not a file name")));
        }
        if data.len() as u64 > MAX_FILE {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{name}: {} bytes is too big", data.len())));
        }
        let parent = self.lookup(dir)?;
        if !parent.is_dir() {
            return Err(Error::new(ErrorKind::NotADirectory, format!("{dir} is not a directory")));
        }
        let mut entries = self.entries(&parent)?;
        if entries.iter().any(|(n, _, _)| n == name.as_bytes()) {
            return Err(Error::new(ErrorKind::AlreadyExists, format!("{dir}/{name} exists")));
        }
        let nid = self.new_file(dir, &parent, &entries, data)?;
        entries.push((name.as_bytes().to_vec(), nid, FT_REG));
        self.rewrite_dir(&parent, entries)
    }

    /// Has the regular file `path` (absolute) hold `data`, of any length: a new inode with the old one's owner, mode and SELinux
    /// label, which every other name of a hard-linked file doesn't see.
    pub fn replace_file(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        let old = self.lookup(path)?;
        if old.mode & S_IFMT != S_IFREG {
            return Err(bad(format!("{path} is not a regular file")));
        }
        if data.len() as u64 > MAX_FILE {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{path}: {} bytes is too big", data.len())));
        }
        let (dir, name) = path.trim_end_matches('/').rsplit_once('/').ok_or_else(|| bad(format!("{path} is not absolute")))?;
        let parent = self.lookup(if dir.is_empty() { "/" } else { dir })?;
        let mut entries = self.entries(&parent)?;
        let i = entries
            .iter()
            .position(|(n, _, _)| n == name.as_bytes())
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("{path}: no {name}")))?;
        entries[i].1 = self.new_inode(path, &old, true, data)?;
        self.rewrite_dir(&parent, entries)
    }

    /// Puts `edits` (byte in the file, bytes) into the compressed regular file `path` (absolute) where it is, taking no new block:
    /// the clusters they are in are compressed again, smaller than `mkfs.erofs` does it (#5968). False, and nothing changed, when
    /// one doesn't fit, or the file isn't compressed that way. Every other name of a hard-linked file sees the change.
    pub fn edit_in_place(&mut self, path: &str, edits: &[(u64, Vec<u8>)]) -> io::Result<bool> {
        let ino = self.lookup(path)?;
        if ino.mode & S_IFMT != S_IFREG || ino.size > MAX_FILE {
            return Err(bad(format!("{path} is not a regular file of a size this reads")));
        }
        if edits.iter().any(|(at, bytes)| at.checked_add(bytes.len() as u64).is_none_or(|end| end > ino.size)) {
            return Err(bad(format!("{path}: an edit past its end")));
        }
        if !matches!(ino.layout(), zdata::LAYOUT_COMPRESSED_FULL | zdata::LAYOUT_COMPRESSED_COMPACT) {
            return Ok(false);
        }
        let Some(clusters) = zdata::edited(self, &ino, edits)? else { return Ok(false) };
        for (at, bytes) in clusters {
            self.write_at(at, &bytes)?;
        }
        Ok(true)
    }

    /// A new regular file holding `data` for the directory `parent`, named `dir` in errors: its inode number.
    fn new_file(&mut self, dir: &str, parent: &Inode, entries: &[Entry], data: &[u8]) -> io::Result<u64> {
        // The owner, mode and label of a regular file beside it, or the directory's own.
        let mut like = None;
        for (_, nid, ft) in entries {
            if *ft == FT_REG {
                let i = self.inode(*nid)?;
                if i.mode & S_IFMT == S_IFREG {
                    like = Some(i);
                    break;
                }
            }
        }
        let regular = like.is_some();
        self.new_inode(dir, &like.unwrap_or(parent.clone()), regular, data)
    }

    /// A new inode of a regular file holding `data`, with `like`'s owner and label, and its mode when that is a `regular` file's:
    /// its number. `of` names it in errors.
    fn new_inode(&mut self, of: &str, like: &Inode, regular: bool, data: &[u8]) -> io::Result<u64> {
        if like.format & !FORMAT_KNOWN != 0 {
            return Err(unsupported(format!("inode format {:#x} in {of}", like.format)));
        }
        let mut head = self.read_at(like.at, like.head)?;
        let label = self.selinux_only(like)?;
        head[2..4].copy_from_slice(&(if label.is_empty() { 0 } else { 1 + (label.len() - 12) / 4 } as u16).to_le_bytes());
        head.extend(label);
        if !regular {
            head[4..6].copy_from_slice(&(S_IFREG | 0o644).to_le_bytes());
        }
        let extended = like.format & 1 != 0;
        // The header and the label of a sibling with many of them can outgrow the block.
        let placing = math::new_inode(head.len() as u64, data.len() as u64, self.block)
            .ok_or_else(|| bad(format!("the inode header and xattrs of {of} don't fit a block")))?;
        let (inline, data_blocks) = (placing.inline, placing.data_blocks);
        // The inode number first, so a refusal stages nothing.
        let nid =
            math::new_nid(self.next, self.block, self.meta).ok_or_else(|| bad("the metadata area starts after the new inode's block"))?;
        let at = self.alloc(1 + data_blocks)?;
        let layout = if inline { LAYOUT_FLAT_INLINE } else { LAYOUT_FLAT_PLAIN };
        head[0..2].copy_from_slice(&((like.format & 1) | (layout << 1)).to_le_bytes());
        if extended {
            head[8..16].copy_from_slice(&(data.len() as u64).to_le_bytes());
            head[44..48].copy_from_slice(&1u32.to_le_bytes());
        } else {
            head[8..12].copy_from_slice(&u32::try_from(data.len()).map_err(|_| bad("too big for a compact inode"))?.to_le_bytes());
            head[6..8].copy_from_slice(&1u16.to_le_bytes());
        }
        let raw = if inline { NULL_ADDR } else { u32::try_from(at + 1).map_err(|_| bad("block address past 32 bits"))? };
        head[16..20].copy_from_slice(&raw.to_le_bytes());
        let ino = self.bump_inos()?;
        head[20..24].copy_from_slice(&ino.to_le_bytes());
        let mut first = vec![0u8; self.block as usize];
        first[..head.len()].copy_from_slice(&head);
        if inline {
            first[head.len()..head.len() + data.len()].copy_from_slice(data);
        } else {
            for (i, chunk) in data.chunks(self.block as usize).enumerate() {
                let mut b = vec![0u8; self.block as usize];
                b[..chunk.len()].copy_from_slice(chunk);
                let n = math::data_block(at, i as u64, data_blocks).ok_or_else(|| bad("a data block past the new file's blocks"))?;
                self.staged.insert(n, b);
            }
        }
        self.staged.insert(at, first);
        Ok(nid)
    }

    /// `like`'s extended attributes cut down to `security.selinux` (shared or inline): the xattr
    /// body as stored after the header, or nothing when it has no label. Others, such as
    /// `security.capability`, belong to the sibling's binary and not to a new file.
    fn selinux_only(&self, like: &Inode) -> io::Result<Vec<u8>> {
        if like.xattrs == 0 {
            return Ok(Vec::new());
        }
        let body = self.read_at(like.at + like.head as u64, like.xattrs)?;
        let shared = body[4] as usize;
        let is_label = |e: &[u8]| {
            e.len() >= 4 + SELINUX.len()
                && e[0] as usize == SELINUX.len()
                && e[1] == XATTR_INDEX_SECURITY
                && &e[4..4 + SELINUX.len()] == SELINUX
        };
        let mut ids = Vec::new();
        for i in 0..shared {
            let from =
                math::shared_id(i as u64, body.len() as u64).ok_or_else(|| bad("shared xattr ids past the inode's xattrs"))? as usize;
            let id = &body[from..from + 4];
            let at = math::shared_xattr_at(self.xattr_area, u32_at(id, 0)).ok_or_else(|| bad("a shared xattr past 64 bits"))?;
            if is_label(&self.read_at(at, 4 + SELINUX.len())?) {
                ids.extend_from_slice(id);
            }
        }
        let mut inline = Vec::new();
        let mut at = 12 + shared * 4;
        while at + 4 <= body.len() {
            let end = math::inline_entry(at as u64, body.len() as u64, body[at], u16_at(&body, at + 2))
                .ok_or_else(|| bad("an inline xattr past the inode's xattrs"))? as usize;
            let e = &body[at..end];
            if is_label(e) {
                inline.extend_from_slice(e);
            }
            at = end;
        }
        if ids.is_empty() && inline.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = body[..12].to_vec();
        out[4] = (ids.len() / 4) as u8;
        out.extend(ids);
        out.extend(inline);
        Ok(out)
    }

    /// The directory `dir`'s entries written again into new blocks, and its inode pointed at them.
    fn rewrite_dir(&mut self, dir: &Inode, mut entries: Vec<Entry>) -> io::Result<()> {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let (blocks, size) = pack_dir(&entries, self.block as usize)?;
        let at = self.alloc(blocks.len() as u64)?;
        for (i, b) in blocks.into_iter().enumerate() {
            self.staged.insert(at + i as u64, b);
        }
        let mut head = self.read_at(dir.at, dir.head)?;
        head[0..2].copy_from_slice(&((dir.format & !(7 << 1)) | (LAYOUT_FLAT_PLAIN << 1)).to_le_bytes());
        if dir.head == 64 {
            head[8..16].copy_from_slice(&size.to_le_bytes());
        } else {
            head[8..12].copy_from_slice(&u32::try_from(size).map_err(|_| bad("directory too big"))?.to_le_bytes());
        }
        head[16..20].copy_from_slice(&u32::try_from(at).map_err(|_| bad("block address past 32 bits"))?.to_le_bytes());
        self.write_at(dir.at, &head)
    }

    /// `n` free blocks in a row: the first one's number.
    fn alloc(&mut self, n: u64) -> io::Result<u64> {
        let at = self.next;
        let Some(next) = math::alloc_range(at, n, self.end) else {
            return Err(Error::new(
                ErrorKind::StorageFull,
                format!("no room past the EROFS filesystem for {n} more blocks (blocks {at}..{} are free)", self.end),
            ));
        };
        for b in at..next {
            let data = self.read_at(b * self.block, self.block as usize)?;
            if data.iter().any(|&x| x != 0) {
                return Err(bad(format!("block {b} past the EROFS filesystem isn't free (it isn't zeros)")));
            }
        }
        self.next = next;
        self.grow_to(next)?;
        Ok(at)
    }

    /// The superblock's `blocks` raised to `blocks`, its checksum kept.
    fn grow_to(&mut self, blocks: u64) -> io::Result<()> {
        let mut sb = self.read_at(SUPERBLOCK as u64, 128)?;
        let new = u32::try_from(blocks).map_err(|_| bad("block count past 32 bits"))?;
        if new > u32_at(&sb, 36) {
            sb[36..40].copy_from_slice(&new.to_le_bytes());
            self.write_at(SUPERBLOCK as u64, &sb)?;
        }
        self.checksum()
    }

    /// The superblock's `inos` raised by one: the new inode's number (`i_ino`).
    fn bump_inos(&mut self) -> io::Result<u32> {
        let mut sb = self.read_at(SUPERBLOCK as u64, 128)?;
        let inos = u64_at(&sb, 16) + 1;
        sb[16..24].copy_from_slice(&inos.to_le_bytes());
        self.write_at(SUPERBLOCK as u64, &sb)?;
        self.checksum()?;
        u32::try_from(inos).map_err(|_| bad("inode count past 32 bits"))
    }

    /// `SB_CHKSUM`: CRC-32C (seed !0, no final inversion) of the first block from the superblock
    /// on, its checksum field zero.
    fn checksum(&mut self) -> io::Result<()> {
        let mut first = self.read_at(0, self.block as usize)?;
        sb_checksum(&mut first);
        self.write_at(SUPERBLOCK as u64 + 4, &first[SUPERBLOCK + 4..SUPERBLOCK + 8])
    }

    fn lookup(&self, path: &str) -> io::Result<Inode> {
        if !path.starts_with('/') {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{path} is not absolute")));
        }
        let mut ino = self.inode(self.root)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !ino.is_dir() {
                return Err(Error::new(ErrorKind::NotFound, format!("{path}: {part}'s parent is not a directory")));
            }
            let (_, nid, _) = self
                .entries(&ino)?
                .into_iter()
                .find(|(n, _, _)| n == part.as_bytes())
                .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("{path}: no {part}")))?;
            ino = self.inode(nid)?;
        }
        Ok(ino)
    }

    fn inode(&self, nid: u64) -> io::Result<Inode> {
        let at = math::inode_at(nid, self.meta, self.len).ok_or_else(|| bad(format!("inode {nid} is past the partition")))?;
        let h = self.read_at(at, 64)?;
        let format = u16_at(&h, 0);
        let head = math::head_len(format) as usize;
        let xattrs = math::xattr_len(u16_at(&h, 2)) as usize;
        let size = if head == 64 { u64_at(&h, 8) } else { u64::from(u32_at(&h, 8)) };
        Ok(Inode { at, format, mode: u16_at(&h, 4), size, raw: u32_at(&h, 16), head, xattrs })
    }

    /// The first byte of `ino`'s flat data: its `raw` block.
    fn data_start(&self, ino: &Inode) -> io::Result<u64> {
        math::data_start(ino.raw, self.block).ok_or_else(|| bad("a data block address past 64 bits"))
    }

    fn data(&self, ino: &Inode) -> io::Result<Vec<u8>> {
        if ino.size > MAX_FILE {
            return Err(bad(format!("{} bytes is too big to read", ino.size)));
        }
        let size = ino.size as usize;
        match ino.layout() {
            LAYOUT_FLAT_PLAIN => self.read_at(self.data_start(ino)?, size),
            LAYOUT_FLAT_INLINE => {
                let tail = math::inline_tail(ino.at, ino.head as u64, ino.xattrs as u64, ino.size, self.block)
                    .ok_or_else(|| bad("an inline tail crosses a block"))?;
                let mut out = if tail.full > 0 { self.read_at(self.data_start(ino)?, tail.full as usize)? } else { Vec::new() };
                out.extend(self.read_at(tail.tail_at, tail.len as usize)?);
                Ok(out)
            }
            zdata::LAYOUT_COMPRESSED_FULL | zdata::LAYOUT_COMPRESSED_COMPACT if !ino.is_dir() => zdata::read(self, ino),
            other => Err(unsupported(format!("EROFS data layout {other} (compressed or chunked)"))),
        }
    }

    fn entries(&self, dir: &Inode) -> io::Result<Vec<Entry>> {
        let data = self.data(dir)?;
        let mut out = Vec::new();
        for blk in data.chunks(self.block as usize) {
            out.extend(parse_dir_block(blk)?);
        }
        Ok(out)
    }

    /// `n` bytes at `off` in the filesystem, the staged blocks laid over the file's.
    fn read_at(&self, off: u64, n: usize) -> io::Result<Vec<u8>> {
        if math::read_range(off, n as u64, self.len).is_none() {
            return Err(bad(format!("bytes {off}+{n} are past the partition")));
        }
        let mut out = vec![0u8; n];
        self.file.read_exact_at(&mut out, self.base + off)?;
        let Some((first, last)) = math::block_range(off, n as u64, self.block) else {
            return Ok(out);
        };
        for (&b, data) in self.staged.range(first..=last) {
            if let Some(p) = math::staged_piece(b, off, n as u64, self.block) {
                let (at, within, len) = (p.at as usize, p.within as usize, p.len as usize);
                out[at..at + len].copy_from_slice(&data[within..within + len]);
            }
        }
        Ok(out)
    }

    /// Stages `data` at `off`: each block it touches, read (with earlier edits) and changed.
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        let mut pos = 0usize;
        while pos < data.len() {
            let p = math::write_piece(off, pos as u64, data.len() as u64, self.block, self.len)
                .ok_or_else(|| bad(format!("bytes {off}+{} are past the partition", data.len())))?;
            let b = p.block;
            if !self.staged.contains_key(&b) {
                let cur = self.read_at(b * self.block, self.block as usize)?;
                self.staged.insert(b, cur);
            }
            let (within, n) = (p.within as usize, p.len as usize);
            self.staged.get_mut(&b).expect("staged")[within..within + n].copy_from_slice(&data[pos..pos + n]);
            pos += n;
        }
        Ok(())
    }
}

/// `first` (block 0) with its `SB_CHKSUM` computed again, when the filesystem has one.
fn sb_checksum(first: &mut [u8]) {
    if u32_at(first, SUPERBLOCK + 8) & COMPAT_SB_CHKSUM == 0 {
        return;
    }
    first[SUPERBLOCK + 4..SUPERBLOCK + 8].fill(0);
    let crc = crc32c(!0, &first[SUPERBLOCK..]);
    first[SUPERBLOCK + 4..SUPERBLOCK + 8].copy_from_slice(&crc.to_le_bytes());
}

/// The entries of one directory block (or the last block's used part): 12-byte dirents, then
/// their names, each ending where the next begins (the last at a NUL or the block's end).
fn parse_dir_block(blk: &[u8]) -> io::Result<Vec<Entry>> {
    if blk.len() < DIRENT {
        return Err(bad("a directory block shorter than one entry"));
    }
    let first = u16_at(blk, 8) as usize;
    let n = math::dir_entries(first as u64, blk.len() as u64).ok_or_else(|| bad(format!("a directory block's first name at {first}")))?
        as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let d = &blk[i * DIRENT..(i + 1) * DIRENT];
        let start = u16_at(d, 8) as usize;
        let end = if i + 1 < n { u16_at(blk, (i + 1) * DIRENT + 8) as usize } else { blk.len() };
        if !math::dir_name_span(first as u64, start as u64, end as u64, blk.len() as u64) {
            return Err(bad("a directory entry's name is out of its block"));
        }
        let name = &blk[start..end];
        let name = &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())];
        out.push((name.to_vec(), u64_at(d, 0), d[10]));
    }
    Ok(out)
}

/// `entries` (sorted) packed into directory blocks of `block` bytes: the blocks and the
/// directory's size (the last block's used part counted).
fn pack_dir(entries: &[Entry], block: usize) -> io::Result<(Vec<Vec<u8>>, u64)> {
    let mut groups: Vec<&[Entry]> = Vec::new();
    let (mut start, mut used) = (0usize, 0usize);
    for (i, (name, _, _)) in entries.iter().enumerate() {
        match math::dir_step(used as u64, name.len() as u64, block as u64) {
            math::DirStep::TooBig => return Err(bad("a directory entry bigger than a block")),
            math::DirStep::NewBlock { used: u } => {
                groups.push(&entries[start..i]);
                (start, used) = (i, u as usize);
            }
            math::DirStep::Fits { used: u } => used = u as usize,
        }
    }
    groups.push(&entries[start..]);
    let mut blocks = Vec::with_capacity(groups.len());
    for g in &groups {
        let mut b = vec![0u8; block];
        let mut name_at = g.len() * DIRENT;
        for (i, (name, nid, ft)) in g.iter().enumerate() {
            let d = &mut b[i * DIRENT..(i + 1) * DIRENT];
            d[0..8].copy_from_slice(&nid.to_le_bytes());
            let at16 =
                math::dir_name_at(name_at as u64, name.len() as u64, block as u64).ok_or_else(|| bad("a directory name past its block"))?;
            d[8..10].copy_from_slice(&at16.to_le_bytes());
            d[10] = *ft;
            b[name_at..name_at + name.len()].copy_from_slice(name);
            name_at += name.len();
        }
        blocks.push(b);
    }
    let last: usize = groups.last().map_or(0, |g| g.iter().map(|(n, _, _)| DIRENT + n.len()).sum());
    Ok((blocks, ((groups.len() - 1) * block + last) as u64))
}

/// A small EROFS image for tests, laid out as `mkfs.erofs` lays Android's: compact inodes, each
/// directory and file `FLAT_INLINE` with its SELinux label inline, `SB_CHKSUM` set.
pub mod fixture {
    use super::*;

    /// A node of the tree: a directory of children, or a file's bytes; each with a label.
    pub enum Node {
        Dir(&'static str, Vec<(String, Node)>),
        File(&'static str, Vec<u8>),
    }

    const BLOCK: usize = 4096;

    /// The image: `size` bytes (the filesystem first, zeros after), the filesystem's length.
    pub fn image(root: Node, size: usize) -> (Vec<u8>, usize) {
        image_with(root, size, Opts::default())
    }

    /// Variations of the image.
    #[derive(Default, Clone, Copy)]
    pub struct Opts {
        /// The metadata area starts at block 0, and the root's inode is in it (byte 2048).
        pub meta_in_block0: bool,
        /// Every inode also carries a `security.capability` xattr, after its label.
        pub capability: bool,
        /// Files of a block or more are compressed with LZ4, two blocks of the file to a cluster of one; one whose blocks
        /// don't compress to half can't be in it.
        pub compressed: bool,
    }

    /// `data` compressed for blocks from `next` on: its map header and full index, and the clusters.
    fn compress(data: &[u8], next: usize) -> (Vec<u8>, Vec<u8>) {
        let (mut index, mut clusters) = (vec![0u8; 8], Vec::new());
        for (k, two) in data.chunks(2 * BLOCK).enumerate() {
            let block = lz4::smallest(two);
            clusters.resize((k + 1) * BLOCK - block.len(), 0);
            clusters.extend(block);
            // HEAD1 at the start of its cluster, then the one NONHEAD that goes on with it.
            index.extend([1, 0, 0, 0]);
            index.extend(((next + k) as u32).to_le_bytes());
            if two.len() > BLOCK {
                index.extend([2, 0, 0, 0, 1, 0, 1, 0]);
            }
        }
        (index, clusters)
    }

    pub fn image_with(root: Node, size: usize, opts: Opts) -> (Vec<u8>, usize) {
        // Each inode gets a block of its own from block 1 (the metadata area), its full data
        // blocks after all of them.
        let mut flat: Vec<(Option<usize>, &Node)> = Vec::new();
        fn walk<'n>(n: &'n Node, parent: Option<usize>, flat: &mut Vec<(Option<usize>, &'n Node)>) {
            let me = flat.len();
            flat.push((parent, n));
            if let Node::Dir(_, kids) = n {
                for (_, k) in kids {
                    walk(k, Some(me), flat);
                }
            }
        }
        walk(&root, None, &mut flat);
        let at_of = |i: usize| if opts.meta_in_block0 && i == 0 { 2048 } else { (1 + i) * BLOCK };
        let nid = |i: usize| if opts.meta_in_block0 { (at_of(i) / 32) as u64 } else { (i * BLOCK / 32) as u64 };
        let mut img = vec![0u8; size];
        let mut next = 1 + flat.len();
        // Each directory's children, by name and index: a depth-first walk meets them in order.
        let mut kids_of: Vec<Vec<(String, usize)>> = vec![Vec::new(); flat.len()];
        for (i, (parent, _)) in flat.iter().enumerate() {
            if let (Some(p), Node::Dir(_, k)) = (parent, flat[parent.unwrap_or(0)].1) {
                let name = k[kids_of[*p].len()].0.clone();
                kids_of[*p].push((name, i));
            }
        }
        for (i, (parent, node)) in flat.iter().enumerate() {
            let (label, data, mode) = match node {
                Node::Dir(label, _) => {
                    let mut e: Vec<Entry> = vec![(b".".to_vec(), nid(i), FT_DIR), (b"..".to_vec(), nid(parent.unwrap_or(i)), FT_DIR)];
                    for (name, k) in &kids_of[i] {
                        let ft = if matches!(flat[*k].1, Node::Dir(..)) { FT_DIR } else { FT_REG };
                        e.push((name.as_bytes().to_vec(), nid(*k), ft));
                    }
                    e.sort_by(|a, b| a.0.cmp(&b.0));
                    let (blocks, size) = pack_dir(&e, BLOCK).expect("pack");
                    let mut d: Vec<u8> = blocks.concat();
                    d.truncate(size as usize);
                    (*label, d, S_IFDIR | 0o755)
                }
                Node::File(label, data) => (*label, data.clone(), S_IFREG | 0o644),
            };
            // security.selinux, inline: the body header, one entry, its name and value.
            let value = format!("{label}\0");
            let mut x = vec![0u8; 12];
            x.extend([7u8, XATTR_INDEX_SECURITY]);
            x.extend((value.len() as u16).to_le_bytes());
            x.extend(b"selinux");
            x.extend(value.as_bytes());
            if opts.capability {
                x.resize(x.len().next_multiple_of(4), 0);
                x.extend([10u8, XATTR_INDEX_SECURITY, 20, 0]);
                x.extend(b"capability");
                x.extend([0xCAu8; 20]);
            }
            while !x.len().is_multiple_of(4) {
                x.push(0);
            }
            let icount = 1 + (x.len() - 12) / 4;
            let compressed = opts.compressed && mode & S_IFMT == S_IFREG && data.len() >= BLOCK;
            let (layout, size) = (if compressed { zdata::LAYOUT_COMPRESSED_FULL } else { LAYOUT_FLAT_INLINE }, data.len());
            let data = if compressed {
                let (index, clusters) = compress(&data, next);
                // The index is where an inline tail would be, 8-byte aligned.
                x.resize((32 + x.len()).next_multiple_of(8) - 32, 0);
                [clusters, index].concat()
            } else {
                data
            };
            let full = if compressed { size.div_ceil(2 * BLOCK) * BLOCK } else { size / BLOCK * BLOCK };
            let raw = if full > 0 {
                let at = next;
                next += full / BLOCK;
                img[at * BLOCK..at * BLOCK + full].copy_from_slice(&data[..full]);
                at as u32
            } else {
                NULL_ADDR
            };
            let at = at_of(i);
            let h = &mut img[at..at + 32];
            h[0..2].copy_from_slice(&(layout << 1).to_le_bytes());
            h[2..4].copy_from_slice(&(icount as u16).to_le_bytes());
            h[4..6].copy_from_slice(&mode.to_le_bytes());
            h[6..8].copy_from_slice(&1u16.to_le_bytes());
            h[8..12].copy_from_slice(&(size as u32).to_le_bytes());
            h[16..20].copy_from_slice(&raw.to_le_bytes());
            h[20..24].copy_from_slice(&(i as u32 + 1).to_le_bytes());
            img[at + 32..at + 32 + x.len()].copy_from_slice(&x);
            let tail = &data[full..];
            assert!(32 + x.len() + tail.len() <= BLOCK, "a fixture tail that doesn't fit");
            img[at + 32 + x.len()..at + 32 + x.len() + tail.len()].copy_from_slice(tail);
        }
        let sb = &mut img[SUPERBLOCK..SUPERBLOCK + 128];
        sb[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        sb[8..12].copy_from_slice(&COMPAT_SB_CHKSUM.to_le_bytes());
        sb[12] = 12;
        sb[14..16].copy_from_slice(&(nid(0) as u16).to_le_bytes());
        sb[16..24].copy_from_slice(&(flat.len() as u64).to_le_bytes());
        sb[36..40].copy_from_slice(&(next as u32).to_le_bytes());
        sb[40..44].copy_from_slice(&u32::from(!opts.meta_in_block0).to_le_bytes());
        sb[80..84].copy_from_slice(&(if opts.compressed { zdata::INCOMPAT_LZ4_0PADDING } else { 0 }).to_le_bytes());
        let crc = crc32c(!0, &img[SUPERBLOCK..BLOCK]);
        img[SUPERBLOCK + 4..SUPERBLOCK + 8].copy_from_slice(&crc.to_le_bytes());
        (img, next * BLOCK)
    }
}

mod lz4;
#[cfg(test)]
mod tests;
mod zdata;
