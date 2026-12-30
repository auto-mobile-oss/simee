//! Files with file system compression, as macOS's own installers write them: the bytes are kept in 64 KiB
//! blocks of LZFSE, in the `com.apple.decmpfs` attribute when they fit there and else in the resource fork,
//! and the `UF_COMPRESSED` flag has the kernel expand them when the file is read (xnu's `decmpfs.h`).
//!
//! Only a new, empty file can be written this way. LZFSE is what `xip --expand` uses; the encoder is macOS's
//! public `libcompression`. Other hosts, and volumes that are neither APFS nor HFS+, have none of it:
//! [`supported`] says so, and a caller writes the file plainly.
use std::fs::{File, OpenOptions};
use std::io;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

/// The bytes of a file that are compressed as one; every block of a file but its last has as many.
pub const PACK_BLOCK: usize = 64 << 10;

/// The most the attribute may hold, its header included (xnu's `MAX_DECMPFS_XATTR_SIZE`).
const MAX_ATTRIBUTE: usize = 3802;
/// `cmpf`, little endian.
const MAGIC: u32 = 0x636d_7066;
/// LZFSE, in the attribute behind the header or in the resource fork.
const IN_ATTRIBUTE: u32 = 11;
const IN_FORK: u32 = 12;
/// What a block that LZFSE doesn't make smaller begins with; its bytes follow as they are.
const STORED: u8 = 0xff;
/// What a file's space is counted in.
const DISK_BLOCK: u64 = 4096;

/// Bytes as compressed blocks.
#[derive(Default)]
pub struct Packed {
    bytes: Vec<u8>,
    /// Each block's length.
    blocks: Vec<u32>,
}

impl Packed {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Compresses `data`, a file's bytes or a part of them that starts at a multiple of [`PACK_BLOCK`].
pub fn pack(data: &[u8]) -> Packed {
    let mut out = Packed { bytes: Vec::with_capacity(data.len() / 2), blocks: Vec::with_capacity(data.len().div_ceil(PACK_BLOCK)) };
    let mut room = vec![0u8; PACK_BLOCK];
    for block in data.chunks(PACK_BLOCK) {
        let before = out.bytes.len();
        // Room for one byte less than the block has: what doesn't fit is no gain.
        match sys::encode(block, &mut room[..block.len() - 1]) {
            Some(n) => out.bytes.extend_from_slice(&room[..n]),
            None => {
                out.bytes.push(STORED);
                out.bytes.extend_from_slice(block);
            }
        }
        out.blocks.push((out.bytes.len() - before) as u32);
    }
    out
}

/// Whether `path`, or the closest folder above it that exists, is on a volume whose kind has this compression.
/// Writes nothing; [`supported`] tries it.
pub fn volume_has(path: &Path) -> bool {
    path.ancestors().find(|p| p.is_dir()).is_some_and(sys::is_volume)
}

/// Whether new files in the folder `dir` can be compressed: writes a small one of each kind there, reads it
/// back and removes it.
pub fn supported(dir: &Path) -> bool {
    if !sys::is_volume(dir) {
        return false;
    }
    let path = dir.join(format!(".simee-compress-{}", std::process::id()));
    let data: Vec<u8> = (0..20_000u32).flat_map(|n| (n / 3).to_le_bytes()).collect();
    let try_one = |data: &[u8]| -> io::Result<bool> {
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        let same = write(&file, data).and_then(|done| Ok(done && std::fs::read(&path)? == data));
        std::fs::remove_file(&path)?;
        same
    };
    [&data[..], &data[..5000]].into_iter().all(|d| try_one(d).unwrap_or(false))
}

/// Writes `data` as the compressed content of `file`, which is new and empty. `false`: that would save no
/// space or didn't work, and the file is empty as before.
pub fn write(file: &File, data: &[u8]) -> io::Result<bool> {
    if data.len() as u64 <= DISK_BLOCK || data.len() as u64 > u64::from(u32::MAX / 2) {
        return Ok(false);
    }
    let packed = pack(data);
    let inline = packed.blocks.len() == 1 && HEADER + packed.len() <= MAX_ATTRIBUTE;
    let table = table(&packed.blocks);
    // APFS counts a block for the attribute alone too.
    let taken = if inline { DISK_BLOCK } else { ((table.len() + packed.len()) as u64).next_multiple_of(DISK_BLOCK) };
    if taken >= (data.len() as u64).next_multiple_of(DISK_BLOCK) {
        return Ok(false);
    }
    let done = if inline {
        seal(file, IN_ATTRIBUTE, data.len() as u64, &packed.bytes)
    } else {
        sys::set_attribute(file, sys::FORK, &[table, packed.bytes].concat()).and_then(|()| seal(file, IN_FORK, data.len() as u64, &[]))
    };
    if done.is_err() {
        sys::clear(file)?;
    }
    Ok(done.is_ok())
}

/// The attribute's header: magic, kind, the file's size.
const HEADER: usize = 16;

/// Makes `file` a compressed one whose bytes are `inline` or, for [`IN_FORK`], in the resource fork already.
fn seal(file: &File, kind: u32, size: u64, inline: &[u8]) -> io::Result<()> {
    let mut value = Vec::with_capacity(HEADER + inline.len());
    value.extend(MAGIC.to_le_bytes());
    value.extend(kind.to_le_bytes());
    value.extend(size.to_le_bytes());
    value.extend(inline);
    sys::set_attribute(file, sys::DECMPFS, &value)?;
    sys::set_compressed(file, size)
}

/// Where each block starts in the fork, and where the last one ends. The table itself comes first.
fn table(blocks: &[u32]) -> Vec<u8> {
    let mut at = table_len(blocks.len() as u64) as u32;
    let mut out = at.to_le_bytes().to_vec();
    for len in blocks {
        at += len;
        out.extend(at.to_le_bytes());
    }
    out
}

fn table_len(blocks: u64) -> u64 {
    4 * (blocks + 1)
}

/// The resource fork of a large file, written part by part.
pub struct Fork {
    fork: File,
    size: u64,
    blocks: Vec<u32>,
}

impl Fork {
    /// Opens the fork of the new, empty file at `path`, which will have `size` bytes.
    pub fn create(path: &Path, size: u64) -> io::Result<Fork> {
        // The table's offsets have 32 bits; a block stored as it is takes one byte more.
        if size > u64::from(u32::MAX / 2) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut fork = OpenOptions::new().write(true).create(true).truncate(false).open(path.join("..namedfork/rsrc"))?;
        fork.seek(SeekFrom::Start(table_len(size.div_ceil(PACK_BLOCK as u64))))?;
        Ok(Fork { fork, size, blocks: Vec::new() })
    }

    /// Adds the file's next bytes. All parts but the last are whole blocks.
    pub fn push(&mut self, part: &Packed) -> io::Result<()> {
        self.blocks.extend(&part.blocks);
        self.fork.write_all(&part.bytes)
    }

    /// Makes `file`, whose fork this is, a compressed one, once every part is in.
    pub fn finish(mut self, file: &File) -> io::Result<()> {
        if self.blocks.len() as u64 != self.size.div_ceil(PACK_BLOCK as u64) {
            return Err(io::Error::other("a compressed file isn't complete"));
        }
        self.fork.seek(SeekFrom::Start(0))?;
        self.fork.write_all(&table(&self.blocks))?;
        drop(self.fork);
        seal(file, IN_FORK, self.size, &[])
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    use rustix::fs::{XattrFlags, fremovexattr, fsetxattr, fstatfs};

    pub(super) use crate::macos::{encode, set_compressed};

    pub(super) const FORK: &str = "com.apple.ResourceFork";
    pub(super) const DECMPFS: &str = "com.apple.decmpfs";
    /// `XATTR_SHOWCOMPRESSION`: these two attributes are meant as such, not hidden as a compressed file's are.
    const SHOW: XattrFlags = XattrFlags::from_bits_retain(0x20);

    pub(super) fn set_attribute(file: &File, name: &str, value: &[u8]) -> io::Result<()> {
        Ok(fsetxattr(file, name, value, SHOW)?)
    }

    /// Removes what a file that isn't compressed after all got.
    pub(super) fn clear(file: &File) -> io::Result<()> {
        for name in [DECMPFS, FORK] {
            match fremovexattr(file, name) {
                Ok(()) | Err(rustix::io::Errno::NOATTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Whether `dir` is on a file system that has this compression. Elsewhere an attribute would make a second
    /// file beside the first.
    pub(super) fn is_volume(dir: &Path) -> bool {
        let Ok(fs) = File::open(dir).and_then(|d| Ok(fstatfs(d)?)) else { return false };
        let name: Vec<u8> = fs.f_fstypename.iter().map(|c| c.cast_unsigned()).take_while(|c| *c != 0).collect();
        name == b"apfs" || name == b"hfs"
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    pub(super) const FORK: &str = "";
    pub(super) const DECMPFS: &str = "";

    pub(super) fn encode(_: &[u8], _: &mut [u8]) -> Option<usize> {
        None
    }

    pub(super) fn set_attribute(_: &File, _: &str, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn set_compressed(_: &File, _: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn clear(_: &File) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn is_volume(_: &Path) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "compress_tests.rs"]
mod tests;
