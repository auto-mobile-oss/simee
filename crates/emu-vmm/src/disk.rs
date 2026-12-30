//! Disk images backing virtio-blk devices.
//!
//! - `Persistent`: a raw file the guest reads and writes in place. Sparse on APFS, so an empty
//!   10 GiB userdata costs nothing until written, and guest discards punch holes back into it.
//! - `Ephemeral`: a read-only base (a system image in the SDK) with guest writes kept in
//!   memory for the life of the process — the stock emulator's behavior for system and vendor
//!   images unless `-writable-system` is given.
//! - `Persistent` with a patch ([`Disk::shadow`]): the patch reads over the file and guest writes
//!   go to the file (and into the patch where they overlap), so the file never takes the patch:
//!   `-writable-system`'s copy of the system image with the declared CAs and vendor fixes (#3593).
use sim_core::hostfs::FileExt;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use emu_hvf::GuestRam;

const CHUNK: u64 = 4096;
/// Largest buffer of zeroes written at once where a range can't be punched.
const ZERO_BUF: u64 = 1 << 20;

/// How a disk image is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskMode {
    /// Guest writes go to the file.
    Persistent,
    /// Guest writes are kept in memory and discarded at exit.
    Ephemeral,
}

/// A disk in a virtio-blk slot of the board.
#[derive(Clone, Debug)]
pub struct DiskSpec {
    pub slot: u32,
    pub path: PathBuf,
    /// The file to open while the disk doesn't have its own name yet: a device's first boot (#3273).
    pub made_at: Option<PathBuf>,
    pub mode: DiskMode,
    pub serial: String,
    /// Bytes laid over the disk before the guest boots, as (offset, data): emu's system CA (#713)
    /// and vendor fixes. The file is never written with them: an ephemeral disk keeps them with
    /// its changes, a persistent one (`-writable-system`'s copy) reads them over its file.
    pub patch: Option<std::sync::Arc<DiskPatch>>,
}

impl DiskSpec {
    /// The file to open. `path` stays what the disk is known by (its messages, the Bluetooth address).
    pub fn file(&self) -> &Path {
        self.made_at.as_deref().unwrap_or(&self.path)
    }
}

/// Writes at byte offsets, laid over an ephemeral disk's base ([`Disk::preload`]).
pub type DiskPatch = Vec<(u64, Vec<u8>)>;

pub struct Disk {
    /// Whether a guest FLUSH reaches the drive (see `set_fsync`).
    fsync: Arc<AtomicBool>,
    file: File,
    size: u64,
    /// Granularity `F_PUNCHHOLE` accepts: the host filesystem's block size.
    block: u64,
    /// Cleared once the host filesystem reports it can't punch holes.
    punch: bool,
    overlay: Option<Overlay>,
    /// The overlay is a patch shadowing a persistent file ([`Disk::shadow`]): guest writes reach
    /// the file.
    shadowed: bool,
    /// Syncs [`Disk::sync`] made (the stop's; a guest FLUSH under `-disk-cache fsync` isn't one).
    syncs: u32,
    #[cfg(test)]
    full: Option<io::ErrorKind>,
}

/// An ephemeral disk's in-memory changes on top of its read-only base.
#[derive(Default)]
struct Overlay {
    /// Chunks the guest wrote, keyed by chunk-aligned offset. They take precedence over `zeroed`.
    chunks: BTreeMap<u64, Box<[u8]>>,
    /// Chunk-aligned ranges the guest discarded or zeroed, `start -> end`, disjoint and
    /// non-adjacent: a whole-disk trim costs one entry, not one per chunk.
    zeroed: BTreeMap<u64, u64>,
}

impl Overlay {
    /// End of the zeroed range containing `off`, if any.
    fn zeroed_at(&self, off: u64) -> Option<u64> {
        self.zeroed.range(..=off).next_back().map(|(_, &end)| end).filter(|&end| end > off)
    }

    /// Start of the first zeroed range at or after `off`.
    fn next_zeroed(&self, off: u64) -> Option<u64> {
        self.zeroed.range(off..).next().map(|(&start, _)| start)
    }

    fn touches(&self, offset: u64, len: u64) -> bool {
        self.chunks.range(offset / CHUNK * CHUNK..offset + len).next().is_some()
            || self.zeroed_at(offset).is_some()
            || self.zeroed.range(offset..offset + len).next().is_some()
    }

    /// Marks chunk-aligned `[start, end)` as zeroes, dropping any chunks written there.
    fn add_zeroed(&mut self, start: u64, end: u64) {
        let mut tail = self.chunks.split_off(&start);
        let mut rest = tail.split_off(&end);
        self.chunks.append(&mut rest);
        let (mut s, mut e) = (start, end);
        if let Some((&ps, &pe)) = self.zeroed.range(..s).next_back()
            && pe >= s
        {
            s = ps;
            e = e.max(pe);
        }
        let merged: Vec<u64> = self.zeroed.range(s..=e).map(|(&k, _)| k).collect();
        for k in merged {
            if let Some(ke) = self.zeroed.remove(&k) {
                e = e.max(ke);
            }
        }
        self.zeroed.insert(s, e);
    }

    fn is_empty(&self) -> bool {
        self.chunks.is_empty() && self.zeroed.is_empty()
    }

    /// The writable copy of the chunk at `chunk`, created from the base (or zeroes) on first
    /// use. `overwrite`: the caller replaces all of it, so a new chunk skips reading the base.
    fn chunk_mut(&mut self, base: &File, chunk: u64, overwrite: bool) -> io::Result<&mut [u8]> {
        let from_zeroes = overwrite || self.zeroed_at(chunk).is_some();
        Ok(match self.chunks.entry(chunk) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let mut data = vec![0u8; CHUNK as usize].into_boxed_slice();
                if !from_zeroes {
                    read_at(base, &mut data, chunk)?;
                }
                e.insert(data)
            }
        })
    }
}

fn mem_err(e: emu_hvf::MemError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e)
}

impl Disk {
    pub fn persistent(path: &Path) -> io::Result<Disk> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len();
        let block = fs_block_size(&file).filter(|b| b.is_power_of_two() && *b >= 512).unwrap_or(CHUNK);
        Ok(Disk {
            file,
            size,
            block,
            punch: true,
            overlay: None,
            shadowed: false,
            fsync: Arc::default(),
            syncs: 0,
            #[cfg(test)]
            full: None,
        })
    }

    pub fn ephemeral(path: &Path) -> io::Result<Disk> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Disk {
            file,
            size,
            block: CHUNK,
            punch: false,
            overlay: Some(Overlay::default()),
            shadowed: false,
            fsync: Arc::default(),
            syncs: 0,
            #[cfg(test)]
            full: None,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Puts `data` at `offset` into an ephemeral disk's changes, as if the guest had written it
    /// there: how a patch over a read-only image is laid before a boot. A persistent disk refuses,
    /// as its file would change.
    pub fn preload(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.check(offset, data.len() as u64)?;
        if self.overlay.is_none() || self.shadowed {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "only an ephemeral disk takes a patch"));
        }
        self.lay(offset, data)
    }

    /// Lays `data` at `offset` over a persistent disk's file without writing it: reads see the
    /// patch, and a guest write over it changes the file and the patch alike, so the guest reads
    /// back what it wrote while the file never holds the patch. An ephemeral disk refuses
    /// ([`Disk::preload`] is its way).
    pub fn shadow(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.check(offset, data.len() as u64)?;
        if self.overlay.is_some() && !self.shadowed {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "an ephemeral disk takes a patch with preload"));
        }
        self.overlay.get_or_insert_with(Overlay::default);
        self.shadowed = true;
        self.lay(offset, data)
    }

    fn lay(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let Some(overlay) = self.overlay.as_mut() else {
            return Ok(());
        };
        // Chunk by chunk, each piece inside its chunk (proved in verify/).
        let end = offset + data.len() as u64;
        let mut at = offset;
        while let Some(p) = emu_diskmath::piece(at, end, CHUNK) {
            let (pos, start, n) = ((at - offset) as usize, p.start as usize, p.len as usize);
            overlay.chunk_mut(&self.file, p.chunk, n == CHUNK as usize)?[start..start + n].copy_from_slice(&data[pos..pos + n]);
            at += p.len;
        }
        Ok(())
    }

    fn check(&self, offset: u64, len: u64) -> io::Result<()> {
        // Exactly the ranges inside the disk (proved in verify/).
        match emu_diskmath::range_end(offset, len, self.size) {
            Some(_) => Ok(()),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "access beyond end of disk")),
        }
    }

    /// Reads `len` bytes at disk `offset` into guest memory at `gpa`.
    pub fn read_to_guest(&self, mem: &GuestRam, offset: u64, gpa: u64, len: u64) -> io::Result<()> {
        self.read_vectored_to_guest(mem, offset, &[(gpa, len as usize)])
    }

    /// Reads the disk from `offset` into the guest ranges `segs` (`(gpa, len)`, back to back:
    /// a virtio-blk request's data buffers). Where no ephemeral change covers the request that
    /// is one `preadv` straight into guest memory, whatever the number of segments.
    pub fn read_vectored_to_guest(&self, mem: &GuestRam, offset: u64, segs: &[(u64, usize)]) -> io::Result<()> {
        let total: u64 = segs.iter().map(|&(_, len)| len as u64).sum();
        self.check(offset, total)?;
        match &self.overlay {
            Some(ov) if !ov.is_empty() && ov.touches(offset, total) => {
                let mut off = offset;
                for &(gpa, len) in segs {
                    self.read_overlaid(ov, mem, off, gpa, len as u64)?;
                    off += len as u64;
                }
                Ok(())
            }
            _ => mem.read_vectored_from_file(segs, &self.file, offset),
        }
    }

    /// One range of an ephemeral disk whose overlay covers part of it: written chunks from
    /// memory, zeroed ranges as zeroes, the rest from the base.
    fn read_overlaid(&self, ov: &Overlay, mem: &GuestRam, offset: u64, gpa: u64, len: u64) -> io::Result<()> {
        let end = offset + len;
        let mut off = offset;
        while off < end {
            let chunk = off / CHUNK * CHUNK;
            let dst = gpa + (off - offset);
            if let Some(data) = ov.chunks.get(&chunk) {
                let n = (chunk + CHUNK).min(end) - off;
                let i = (off - chunk) as usize;
                mem.write(dst, &data[i..i + n as usize]).map_err(mem_err)?;
                off += n;
                continue;
            }
            // A run of base or zeroed data, up to the next written chunk.
            let stop = ov.chunks.range(chunk + CHUNK..).next().map_or(end, |(&k, _)| k.min(end));
            let n = if let Some(zend) = ov.zeroed_at(off) {
                let n = zend.min(stop) - off;
                mem.zero(dst, n as usize).map_err(mem_err)?;
                n
            } else {
                let n = ov.next_zeroed(off).map_or(stop, |s| s.min(stop)) - off;
                mem.read_from_file(dst, n as usize, &self.file, off)?;
                n
            };
            off += n;
        }
        Ok(())
    }

    /// Writes `len` bytes from guest memory at `gpa` to disk `offset`.
    pub fn write_from_guest(&mut self, mem: &GuestRam, offset: u64, gpa: u64, len: u64) -> io::Result<()> {
        self.write_vectored_from_guest(mem, offset, &[(gpa, len as usize)])
    }

    /// Tests: whether the host has no space left.
    #[cfg(test)]
    pub fn fill(&mut self, full: Option<io::ErrorKind>) {
        self.full = full;
    }

    /// Writes the guest ranges `segs` (`(gpa, len)`, back to back) to the disk from `offset`:
    /// one `pwritev` for a persistent image; an ephemeral disk copies them into its chunks,
    /// reading a chunk's base only when the write leaves part of it as it was.
    pub fn write_vectored_from_guest(&mut self, mem: &GuestRam, offset: u64, segs: &[(u64, usize)]) -> io::Result<()> {
        let total: u64 = segs.iter().map(|&(_, len)| len as u64).sum();
        self.check(offset, total)?;
        #[cfg(test)]
        if let Some(kind) = self.full {
            return Err(kind.into());
        }
        if self.shadowed {
            mem.write_vectored_to_file(segs, &self.file, offset)?;
            return self.overlay.as_mut().map_or(Ok(()), |ov| update_shadow(ov, mem, offset, segs));
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return mem.write_vectored_to_file(segs, &self.file, offset);
        };
        // Check every guest range first: a chunk created for a whole-chunk write starts as
        // zeroes, so a copy that failed halfway would leave zeroes where the base was.
        for &(gpa, len) in segs {
            mem.host_range(gpa, len).ok_or_else(|| mem_err(emu_hvf::MemError { addr: gpa, len: len as u64 }))?;
        }
        let mut off = offset;
        for &(gpa, len) in segs {
            let end = off + len as u64;
            let mut at = off;
            while let Some(p) = emu_diskmath::piece(at, end, CHUNK) {
                let (start, n) = (p.start as usize, p.len as usize);
                let data = overlay.chunk_mut(&self.file, p.chunk, n == CHUNK as usize)?;
                mem.read(gpa + (at - off), &mut data[start..start + n]).map_err(mem_err)?;
                at += p.len;
            }
            off = end;
        }
        Ok(())
    }

    /// Makes `len` bytes at `offset` read back as zeroes and releases their storage where
    /// possible (virtio-blk DISCARD and WRITE_ZEROES). A persistent image gets a hole punched
    /// over the block-aligned interior and explicit zeroes at unaligned edges; an ephemeral disk
    /// records the range in memory and never touches its base.
    pub fn zero_range(&mut self, offset: u64, len: u64) -> io::Result<()> {
        self.check(offset, len)?;
        let end = offset + len;
        if self.shadowed {
            self.zero_file(offset, end)?;
            if let Some(ov) = self.overlay.as_mut() {
                for (&chunk, data) in ov.chunks.range_mut(offset / CHUNK * CHUNK..end) {
                    let (from, to) = (offset.max(chunk) - chunk, end.min(chunk + CHUNK) - chunk);
                    data[from as usize..to as usize].fill(0);
                }
            }
            return Ok(());
        }
        if let Some(ov) = self.overlay.as_mut() {
            // Whole chunks inside the range are recorded as zeroed; the edges are zeroed in place.
            if let Some((first, last)) = emu_diskmath::aligned_interior(offset, end, CHUNK) {
                zero_overlay_bytes(ov, &self.file, offset, first)?;
                zero_overlay_bytes(ov, &self.file, last, end)?;
                ov.add_zeroed(first, last);
            } else {
                zero_overlay_bytes(ov, &self.file, offset, end)?;
            }
            return Ok(());
        }
        self.zero_file(offset, end)
    }

    /// Zeroes `[offset, end)` of the file: a hole over the block-aligned interior where the
    /// filesystem punches one, explicit zeroes elsewhere.
    fn zero_file(&mut self, offset: u64, end: u64) -> io::Result<()> {
        // The hole never frees a byte outside [offset, end) (proved in verify/).
        let Some((first, last)) = emu_diskmath::aligned_interior(offset, end, self.block).filter(|_| self.punch) else {
            return write_zeroes(&self.file, offset, end);
        };
        write_zeroes(&self.file, offset, first)?;
        write_zeroes(&self.file, last, end)?;
        match emu_sparse::punch_hole(&self.file, first, last - first) {
            Ok(()) => Ok(()),
            Err(e) => {
                if no_holes(&e) {
                    self.punch = false;
                }
                write_zeroes(&self.file, first, last)
            }
        }
    }

    /// Whether guest flushes reach the drive (`-disk-cache`), asked at each one, so that it can
    /// change while the guest runs. Without them its writes are only in the host page cache, which
    /// survives an emulator crash but not a host's or a power loss ([`Disk::sync`] runs when it stops).
    pub fn set_fsync(&mut self, on: Arc<AtomicBool>) {
        self.fsync = on;
    }

    pub fn flush(&self) -> io::Result<()> {
        if !self.fsync.load(Ordering::Acquire) || !self.writes_file() {
            return Ok(());
        }
        emu_hvf::host::ordered_sync(&self.file)
    }

    /// Hands a persistent disk's writes to the drive once, whatever `-disk-cache` says: the
    /// machine is stopping (#388), so userdata isn't left half-written in the page cache when a
    /// host crash or power loss follows the stop. Nothing for an ephemeral disk, whose writes
    /// are discarded.
    pub fn sync(&mut self) -> io::Result<()> {
        self.fsync_file()?;
        if self.writes_file() {
            self.syncs += 1;
        }
        Ok(())
    }

    /// How many times [`Disk::sync`] synced the file.
    pub fn syncs(&self) -> u32 {
        self.syncs
    }

    /// Whether guest writes reach the file: a persistent disk, shadowed or not.
    fn writes_file(&self) -> bool {
        self.overlay.is_none() || self.shadowed
    }

    fn fsync_file(&self) -> io::Result<()> {
        if !self.writes_file() {
            return Ok(());
        }
        // Plain fsync hands dirty pages to the drive. std's sync_data/sync_all use F_FULLFSYNC on
        // macOS, which also drains the drive's cache: it made guest FLUSHes (ext4 commits,
        // fsync-heavy first boot) the dominant cost of booting. Data written before a flush has
        // already reached the host page cache, so an emulator crash loses nothing either way.
        #[cfg(unix)]
        return rustix::fs::fsync(&self.file).map_err(io::Error::from);
        // Windows' FlushFileBuffers is what sync_data calls; there is no F_FULLFSYNC to avoid.
        #[cfg(windows)]
        return self.file.sync_data();
    }
}

/// The file system's block size, which holes are punched in multiples of.
#[cfg(unix)]
fn fs_block_size(file: &File) -> Option<u64> {
    rustix::fs::fstatvfs(file).ok().map(|s| s.f_frsize)
}

/// Windows has no `fstatvfs` this crate reads: the default chunk stands in.
#[cfg(windows)]
fn fs_block_size(_file: &File) -> Option<u64> {
    None
}

/// Whether `e` says the file system can't punch holes.
fn no_holes(e: &io::Error) -> bool {
    emu_sparse::is_unsupported(e)
}

/// Copies a guest write at `offset` (`segs`, back to back) into the shadow's chunks it overlaps;
/// the rest of the write is in the file only.
fn update_shadow(ov: &mut Overlay, mem: &GuestRam, offset: u64, segs: &[(u64, usize)]) -> io::Result<()> {
    let mut off = offset;
    for &(gpa, len) in segs {
        let end = off + len as u64;
        for (&chunk, data) in ov.chunks.range_mut(off / CHUNK * CHUNK..end) {
            let (from, to) = (off.max(chunk), end.min(chunk + CHUNK));
            mem.read(gpa + (from - off), &mut data[(from - chunk) as usize..(to - chunk) as usize]).map_err(mem_err)?;
        }
        off = end;
    }
    Ok(())
}

/// Zeroes `[start, end)` of an ephemeral disk chunk by chunk (the partial chunks of a range).
fn zero_overlay_bytes(ov: &mut Overlay, base: &File, start: u64, end: u64) -> io::Result<()> {
    let mut off = start;
    while let Some(p) = emu_diskmath::piece(off, end, CHUNK) {
        if ov.chunks.contains_key(&p.chunk) || ov.zeroed_at(p.chunk).is_none() {
            let (i, n) = (p.start as usize, p.len as usize);
            ov.chunk_mut(base, p.chunk, false)?[i..i + n].fill(0);
        }
        off += p.len;
    }
    Ok(())
}

/// Writes zeroes over `[start, end)` of `file` in bounded pieces.
fn write_zeroes(file: &File, start: u64, end: u64) -> io::Result<()> {
    if start >= end {
        return Ok(());
    }
    let buf = vec![0u8; (end - start).min(ZERO_BUF) as usize];
    let mut off = start;
    while off < end {
        let n = (end - off).min(ZERO_BUF) as usize;
        file.write_all_at(&buf[..n], off)?;
        off += n as u64;
    }
    Ok(())
}

fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        match file.read_at(&mut buf[done..], offset + done as u64) {
            Ok(0) => break, // past EOF reads as zeroes
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Creates a sparse raw image of `size` bytes if `path` doesn't exist.
pub fn ensure_sparse(path: &Path, size: u64) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    let f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.set_len(size)
}

/// Copies `src` to `dst` if `dst` doesn't exist, as an APFS clone when possible (instant, no
/// extra space until either side is written).
pub fn ensure_copy(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.exists() {
        return Ok(());
    }
    std::fs::copy(src, dst).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    const RAM: u64 = 0x4000_0000;

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("emu-disk-{}-{name}", std::process::id()))
    }

    fn read_all(d: &Disk, mem: &GuestRam, len: u64) -> Vec<u8> {
        d.read_to_guest(mem, 0, RAM + 0x10000, len).expect("read");
        let mut got = vec![0u8; len as usize];
        mem.read(RAM + 0x10000, &mut got).expect("r");
        got
    }

    #[test]
    fn ephemeral_keeps_writes_in_memory() {
        let path = tmp("eph");
        std::fs::write(&path, vec![0xaa; 3 * CHUNK as usize]).expect("write");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::ephemeral(&path).expect("open");
        mem.write(RAM, &[1, 2, 3, 4]).expect("w");
        // Straddles chunks 0 and 1.
        d.write_from_guest(&mem, CHUNK - 2, RAM, 4).expect("write");
        let got = read_all(&d, &mem, 3 * CHUNK);
        assert_eq!(&got[CHUNK as usize - 3..CHUNK as usize + 3], &[0xaa, 1, 2, 3, 4, 0xaa]);
        assert!(got[2 * CHUNK as usize..].iter().all(|&b| b == 0xaa));
        assert_eq!(std::fs::read(&path).expect("read")[CHUNK as usize - 2], 0xaa, "base untouched");
        assert!(d.read_to_guest(&mem, 3 * CHUNK - 1, RAM, 2).is_err(), "past the end");
        let _ = std::fs::remove_file(path);
    }

    /// A patch laid over an ephemeral disk reads back over its base, the guest's own writes go
    /// on top of it, and the file never changes; a persistent disk refuses one.
    #[test]
    fn a_preloaded_patch_reads_over_the_base_and_never_reaches_the_file() {
        let path = tmp("preload");
        std::fs::write(&path, vec![0xaa; 3 * CHUNK as usize]).expect("write");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::ephemeral(&path).expect("open");
        d.preload(CHUNK - 2, &[1, 2, 3, 4]).expect("straddling");
        d.preload(2 * CHUNK, &vec![5; CHUNK as usize]).expect("a whole chunk");
        assert!(d.preload(3 * CHUNK - 1, &[0, 0]).is_err(), "past the end");
        let got = read_all(&d, &mem, 3 * CHUNK);
        assert_eq!(&got[CHUNK as usize - 3..CHUNK as usize + 3], &[0xaa, 1, 2, 3, 4, 0xaa]);
        assert!(got[2 * CHUNK as usize..].iter().all(|&b| b == 5));
        mem.write(RAM, &[9]).expect("w");
        d.write_from_guest(&mem, CHUNK, RAM, 1).expect("guest write");
        assert_eq!(read_all(&d, &mem, 3 * CHUNK)[CHUNK as usize - 1..CHUNK as usize + 2], [2, 9, 4]);
        assert!(std::fs::read(&path).expect("read").iter().all(|&b| b == 0xaa), "base untouched");
        let mut p = Disk::persistent(&path).expect("open");
        assert_eq!(p.preload(0, &[1]).expect_err("persistent").kind(), io::ErrorKind::Unsupported);
        assert_eq!(d.shadow(0, &[1]).expect_err("ephemeral").kind(), io::ErrorKind::Unsupported);
        let _ = std::fs::remove_file(path);
    }

    /// `-writable-system` (#3593): a patch shadows a persistent file. Guest writes reach the file,
    /// those over the patch read back as written, and the patch itself never reaches the file.
    #[test]
    fn a_shadow_patch_reads_over_a_persistent_file_that_takes_the_guest_writes() {
        let path = tmp("shadow");
        std::fs::write(&path, vec![0xaa; 3 * CHUNK as usize]).expect("write");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::persistent(&path).expect("open");
        d.shadow(CHUNK - 2, &[1, 2, 3, 4]).expect("straddling");
        assert!(d.shadow(3 * CHUNK - 1, &[0, 0]).is_err(), "past the end");
        assert_eq!(d.preload(0, &[1]).expect_err("shadowed").kind(), io::ErrorKind::Unsupported);
        assert_eq!(read_all(&d, &mem, 3 * CHUNK)[CHUNK as usize - 3..CHUNK as usize + 3], [0xaa, 1, 2, 3, 4, 0xaa]);
        // A write over the patch's second byte and past its chunk, and one elsewhere.
        mem.write(RAM, &[9; 8]).expect("w");
        d.write_from_guest(&mem, CHUNK - 1, RAM, 2).expect("over the patch");
        d.write_from_guest(&mem, 2 * CHUNK + 5, RAM, 8).expect("elsewhere");
        let got = read_all(&d, &mem, 3 * CHUNK);
        assert_eq!(got[CHUNK as usize - 3..CHUNK as usize + 3], [0xaa, 1, 9, 9, 4, 0xaa]);
        assert_eq!(got[2 * CHUNK as usize + 4..2 * CHUNK as usize + 14], [0xaa, 9, 9, 9, 9, 9, 9, 9, 9, 0xaa]);
        // Zeroes over the patch's last byte.
        d.zero_range(CHUNK + 1, 2).expect("zero");
        assert_eq!(read_all(&d, &mem, 3 * CHUNK)[CHUNK as usize - 3..CHUNK as usize + 4], [0xaa, 1, 9, 9, 0, 0, 0xaa]);
        d.sync().expect("sync");
        assert_eq!(d.syncs(), 1, "a shadowed disk's file is synced");
        drop(d);
        // The file holds the guest's writes and never the patch's bytes.
        let file = std::fs::read(&path).expect("read");
        assert_eq!(file[CHUNK as usize - 3..CHUNK as usize + 4], [0xaa, 0xaa, 9, 9, 0, 0, 0xaa]);
        assert_eq!(file[2 * CHUNK as usize + 4..2 * CHUNK as usize + 14], [0xaa, 9, 9, 9, 9, 9, 9, 9, 9, 0xaa]);
        let _ = std::fs::remove_file(path);
    }

    /// Scattered guest pages, as a virtio-blk request carries them, read and written as one
    /// request on both kinds of disk, with an ephemeral overlay covering part of the range.
    #[test]
    fn vectored_requests_match_per_segment_io() {
        const LEN: u64 = 16 * CHUNK;
        let base: Vec<u8> = (0..LEN).map(|i| (i * 13 % 251) as u8).collect();
        let mem = GuestRam::new(RAM, 0x20_0000).expect("ram");
        // Unaligned sizes so segments straddle chunks; every other page so none merge but two do.
        let segs = [(RAM + 0x1_0000, 4096), (RAM + 0x1_2000, 100), (RAM + 0x1_2000 + 100, 3996), (RAM + 0x1_6000, 9000)];
        let total: usize = segs.iter().map(|s| s.1).sum();
        for kind in ["persistent", "ephemeral"] {
            let path = tmp(&format!("vec-{kind}"));
            std::fs::write(&path, &base).expect("write");
            let mut d = if kind == "persistent" { Disk::persistent(&path) } else { Disk::ephemeral(&path) }.expect("open");
            let mut model = base.clone();
            // A small single write first, so the ephemeral overlay touches the vectored range.
            mem.write(RAM, &[0xc3; 10]).expect("w");
            d.write_from_guest(&mem, 3 * CHUNK + 5, RAM, 10).expect("small write");
            model[3 * CHUNK as usize + 5..3 * CHUNK as usize + 15].fill(0xc3);
            // Vectored write from offset CHUNK + 300: a full chunk and partial ones.
            let src: Vec<u8> = (0..total).map(|i| (i % 7 + 1) as u8).collect();
            let mut at = 0;
            for &(gpa, len) in &segs {
                mem.write(gpa, &src[at..at + len]).expect("w");
                at += len;
            }
            d.write_vectored_from_guest(&mem, CHUNK + 300, &segs).expect("writev");
            model[CHUNK as usize + 300..CHUNK as usize + 300 + total].copy_from_slice(&src);
            // Read back vectored from a different offset into the same pages.
            for off in [0, CHUNK + 300, 2 * CHUNK + 1] {
                mem.zero(RAM + 0x1_0000, 0x1_0000).expect("zero");
                d.read_vectored_to_guest(&mem, off, &segs).expect("readv");
                let mut at = off as usize;
                for &(gpa, len) in &segs {
                    let mut got = vec![0u8; len];
                    mem.read(gpa, &mut got).expect("r");
                    assert_eq!(got, model[at..at + len], "{kind} read at {off}, segment {gpa:#x}");
                    at += len;
                }
            }
            assert!(d.read_vectored_to_guest(&mem, LEN - 4096, &segs).is_err(), "{kind}: past the end");
            let _ = std::fs::remove_file(path);
        }
    }

    /// A 128 KiB request in 32 scattered 4 KiB pages: one call per page (what virtio-blk did
    /// before vectored requests) against one vectored call, in alternating rounds in one process
    /// so host noise hits both alike. Prints the median round of each.
    ///     cargo test --release -p simee-emu-vmm disk_vectored_vs_per_segment -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn disk_vectored_vs_per_segment() {
        use std::time::Instant;
        const FILE: u64 = 64 << 20;
        const REQ: u64 = 32 * CHUNK;
        const PER_ROUND: u64 = 2000;
        let path = tmp("vec-bench");
        std::fs::write(&path, (0..FILE).map(|i| (i >> 9) as u8).collect::<Vec<u8>>()).expect("image");
        let mem = GuestRam::new(RAM, 32 << 20).expect("ram");
        let segs: Vec<(u64, usize)> = (0..32).map(|i| (RAM + 0x10_0000 + i * 2 * CHUNK, CHUNK as usize)).collect();
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        for kind in ["persistent", "ephemeral"] {
            for write in [false, true] {
                let (mut per, mut vec) = (Vec::new(), Vec::new());
                for round in 0..14 {
                    // Ephemeral writes start from an empty overlay each round, so every chunk is new.
                    let mut d = if kind == "persistent" { Disk::persistent(&path) } else { Disk::ephemeral(&path) }.expect("open");
                    let vectored = round % 2 == 1;
                    let start = Instant::now();
                    for n in 0..PER_ROUND {
                        let off = n * 7919 % (FILE / REQ) * REQ;
                        match (write, vectored) {
                            (false, false) => {
                                for (i, &(gpa, len)) in segs.iter().enumerate() {
                                    d.read_to_guest(&mem, off + i as u64 * CHUNK, gpa, len as u64).expect("read");
                                }
                            }
                            (false, true) => d.read_vectored_to_guest(&mem, off, &segs).expect("readv"),
                            (true, false) => {
                                for (i, &(gpa, len)) in segs.iter().enumerate() {
                                    d.write_from_guest(&mem, off + i as u64 * CHUNK, gpa, len as u64).expect("write");
                                }
                            }
                            (true, true) => d.write_vectored_from_guest(&mem, off, &segs).expect("writev"),
                        }
                    }
                    let us = start.elapsed().as_secs_f64() * 1e6 / PER_ROUND as f64;
                    if round >= 2 {
                        if vectored { vec.push(us) } else { per.push(us) }
                    }
                }
                let (p, v) = (median(&mut per), median(&mut vec));
                let op = if write { "write" } else { "read" };
                println!("disk {kind:<10} {op:<5} 32x4KiB: per-segment {p:>6.1} us/req, vectored {v:>6.1} us/req ({:.2}x)", p / v);
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ephemeral_whole_chunk_writes_keep_the_base_where_a_copy_fails() {
        let path = tmp("eph-full");
        std::fs::write(&path, vec![0xaa; 4 * CHUNK as usize]).expect("write");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::ephemeral(&path).expect("open");
        mem.write(RAM, &[5; CHUNK as usize]).expect("w");
        // The second range lies outside guest RAM: nothing is applied, not even the first chunk.
        assert!(d.write_vectored_from_guest(&mem, 0, &[(RAM, CHUNK as usize), (RAM + 0x10_0000 - 8, 16)]).is_err());
        assert!(d.overlay.as_ref().expect("overlay").is_empty());
        // A whole-chunk write next to partial ones.
        d.write_vectored_from_guest(&mem, CHUNK - 8, &[(RAM, 8), (RAM, CHUNK as usize), (RAM, 8)]).expect("write");
        let got = read_all(&d, &mem, 4 * CHUNK);
        assert!(got[..CHUNK as usize - 8].iter().all(|&b| b == 0xaa));
        assert!(got[CHUNK as usize - 8..2 * CHUNK as usize + 8].iter().all(|&b| b == 5));
        assert!(got[2 * CHUNK as usize + 8..].iter().all(|&b| b == 0xaa));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn persistent_writes_through() {
        let path = tmp("pers");
        ensure_sparse(&path, 2 * CHUNK).expect("create");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::persistent(&path).expect("open");
        mem.write(RAM, b"data").expect("w");
        d.write_from_guest(&mem, 512, RAM, 4).expect("write");
        d.flush().expect("flush");
        assert_eq!(&std::fs::read(&path).expect("read")[512..516], b"data");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stop_syncs_a_persistent_disk_whatever_the_cache_mode() {
        let path = tmp("sync");
        ensure_sparse(&path, 2 * CHUNK).expect("create");
        let mut d = Disk::persistent(&path).expect("open");
        d.flush().expect("flush");
        assert_eq!(d.syncs(), 0, "a guest FLUSH under -disk-cache unsafe syncs nothing");
        d.sync().expect("sync");
        assert_eq!(d.syncs(), 1, "the stop's sync reaches the file under -disk-cache unsafe");
        let mut e = Disk::ephemeral(&path).expect("open");
        e.sync().expect("sync");
        assert_eq!(e.syncs(), 0, "an ephemeral disk's writes are discarded: nothing to sync");
        let _ = std::fs::remove_file(path);
    }

    // Counts `st_blocks`, and punching holes isn't implemented on Windows.
    #[cfg(unix)]
    #[test]
    fn persistent_zero_range_punches_holes() {
        const LEN: u64 = 4 << 20;
        let path = tmp("punch");
        std::fs::write(&path, vec![0x55u8; LEN as usize]).expect("write");
        File::open(&path).and_then(|f| f.sync_all()).expect("sync");
        let before = std::fs::metadata(&path).expect("meta").blocks();
        let mut d = Disk::persistent(&path).expect("open");
        // Unaligned at both ends: 1000 bytes in, ending 3000 bytes past the 3 MiB mark.
        let (start, end) = (1000, (3 << 20) + 3000);
        d.zero_range(start, end - start).expect("zero");
        d.flush().expect("flush");
        let data = std::fs::read(&path).expect("read");
        assert!(data[..start as usize].iter().all(|&b| b == 0x55), "head preserved");
        assert!(data[start as usize..end as usize].iter().all(|&b| b == 0), "range zeroed");
        assert!(data[end as usize..].iter().all(|&b| b == 0x55), "tail preserved");
        assert_eq!(data.len() as u64, LEN, "length unchanged");
        let after = std::fs::metadata(&path).expect("meta").blocks();
        // st_blocks counts 512-byte units; all but the two partial edge blocks are released.
        assert!(before - after >= ((3 << 20) - 2 * 4096) / 512, "blocks {before} -> {after}");
        assert!(d.zero_range(LEN - 10, 11).is_err(), "past the end");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn persistent_zero_range_within_one_block() {
        let path = tmp("punch-small");
        std::fs::write(&path, vec![0x55u8; 2 * CHUNK as usize]).expect("write");
        let mut d = Disk::persistent(&path).expect("open");
        d.zero_range(CHUNK - 10, 20).expect("zero");
        let data = std::fs::read(&path).expect("read");
        let z = (CHUNK - 10) as usize;
        assert_eq!(data[z - 1], 0x55);
        assert!(data[z..z + 20].iter().all(|&b| b == 0));
        assert_eq!(data[z + 20], 0x55);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ephemeral_zero_range_shadows_base() {
        let path = tmp("eph-zero");
        std::fs::write(&path, vec![0xaa; 4 * CHUNK as usize]).expect("write");
        let mem = GuestRam::new(RAM, 0x10_0000).expect("ram");
        let mut d = Disk::ephemeral(&path).expect("open");
        mem.write(RAM, &[7; 8]).expect("w");
        d.write_from_guest(&mem, CHUNK + 100, RAM, 8).expect("write");
        // Tail of chunk 0, all of chunks 1-2, head of chunk 3.
        let (start, end) = (CHUNK - 10, 3 * CHUNK + 20);
        d.zero_range(start, end - start).expect("zero");
        let got = read_all(&d, &mem, 4 * CHUNK);
        assert!(got[..start as usize].iter().all(|&b| b == 0xaa));
        assert!(got[start as usize..end as usize].iter().all(|&b| b == 0));
        assert!(got[end as usize..].iter().all(|&b| b == 0xaa));
        let ov = d.overlay.as_ref().expect("overlay");
        assert_eq!(ov.chunks.keys().copied().collect::<Vec<_>>(), [0, 3 * CHUNK], "full chunks cost nothing");
        assert_eq!(ov.zeroed.iter().map(|(&s, &e)| (s, e)).collect::<Vec<_>>(), [(CHUNK, 3 * CHUNK)]);

        // A write into a zeroed chunk starts from zeroes, not the base.
        d.write_from_guest(&mem, 2 * CHUNK + 5, RAM, 1).expect("write");
        let got = read_all(&d, &mem, 4 * CHUNK);
        assert_eq!(&got[2 * CHUNK as usize + 4..2 * CHUNK as usize + 7], &[0, 7, 0]);

        // Zeroing chunk 3 merges with the existing range; the newer chunk-2 write survives.
        d.zero_range(3 * CHUNK, CHUNK).expect("zero");
        let ov = d.overlay.as_ref().expect("overlay");
        assert_eq!(ov.zeroed.iter().map(|(&s, &e)| (s, e)).collect::<Vec<_>>(), [(CHUNK, 4 * CHUNK)]);
        assert_eq!(ov.chunks.keys().copied().collect::<Vec<_>>(), [0, 2 * CHUNK]);
        let got = read_all(&d, &mem, 4 * CHUNK);
        assert_eq!(got[2 * CHUNK as usize + 5], 7);
        assert!(got[3 * CHUNK as usize..].iter().all(|&b| b == 0));
        assert!(std::fs::read(&path).expect("read").iter().all(|&b| b == 0xaa), "base untouched");
        let _ = std::fs::remove_file(path);
    }
}
