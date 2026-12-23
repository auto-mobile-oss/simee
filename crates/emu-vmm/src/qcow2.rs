//! A qcow2 overlay holding a few patched clusters of a raw disk image, with the image as its
//! backing file: how software mode lays emu's in-memory fixes ([`crate::disk::DiskPatch`]) over a
//! disk that QEMU opens itself (#4723). The image is only read, and QEMU reads every cluster the
//! overlay doesn't hold straight from it.
//!
//! The file is qcow2 version 2 (QEMU's `docs/interop/qcow2`): one cluster each for the header, the
//! refcount table and its one block, then the L1 table, the L2 tables of the patched ranges, and
//! the patched clusters.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CLUSTER_BITS: u32 = 16;
const CLUSTER: u64 = 1 << CLUSTER_BITS;
/// Entries of 8 bytes in one cluster: an L2 table's reach is this many clusters.
const ENTRIES: u64 = CLUSTER / 8;
/// "This cluster is used once", which QEMU wants on every entry an image without snapshots has.
const COPIED: u64 = 1 << 63;
/// The header extension that names the backing file's format, so QEMU never probes it.
const BACKING_FORMAT: u32 = 0xe279_2aca;

fn invalid(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why.into())
}

/// The overlay's bytes: `base` (at `base_path`, as QEMU is to open it) with `patch` laid over it.
/// A write past the end of `base` is an error.
pub fn overlay(base: &mut (impl Read + Seek), base_path: &Path, patch: &[(u64, Vec<u8>)]) -> io::Result<Vec<u8>> {
    let size = base.seek(SeekFrom::End(0))?;
    let name = base_path.to_str().ok_or_else(|| invalid(format!("{} isn't UTF-8", base_path.display())))?.as_bytes();
    // QEMU's limit on a backing file's name.
    if name.len() > 1023 {
        return Err(invalid(format!("{} is too long a path for an overlay", base_path.display())));
    }
    if size == 0 || !size.is_multiple_of(512) {
        return Err(invalid(format!("{} is {size} bytes, not whole sectors", base_path.display())));
    }

    let mut data: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    for (at, bytes) in patch {
        let end = at.checked_add(bytes.len() as u64).filter(|e| *e <= size);
        let end = end.ok_or_else(|| invalid(format!("a patch at {at:#x} runs past the disk's end")))?;
        let mut from = *at;
        while from < end {
            let index = from / CLUSTER;
            let to = end.min((index + 1) * CLUSTER);
            if let std::collections::btree_map::Entry::Vacant(v) = data.entry(index) {
                let start = index * CLUSTER;
                let mut cluster = vec![0; CLUSTER as usize];
                base.seek(SeekFrom::Start(start))?;
                base.read_exact(&mut cluster[..CLUSTER.min(size - start) as usize])?;
                v.insert(cluster);
            }
            if let Some(cluster) = data.get_mut(&index) {
                let piece = &bytes[(from - at) as usize..(to - at) as usize];
                cluster[(from % CLUSTER) as usize..][..piece.len()].copy_from_slice(piece);
            }
            from = to;
        }
    }

    let l1_entries = size.div_ceil(CLUSTER * ENTRIES);
    let l1_clusters = (l1_entries * 8).div_ceil(CLUSTER);
    let mut tables: Vec<u64> = data.keys().map(|i| i / ENTRIES).collect();
    tables.dedup();
    let (refcounts, block, l1) = (1, 2, 3);
    let l2 = l1 + l1_clusters;
    let first = l2 + tables.len() as u64;
    let clusters = first + data.len() as u64;
    // One refcount block of 16-bit counts covers 2 GiB of overlay.
    if clusters > CLUSTER / 2 {
        return Err(invalid("the patch is too large for an overlay"));
    }

    let mut out = vec![0u8; (clusters * CLUSTER) as usize];
    let mut put = |at: u64, bytes: &[u8]| out[at as usize..][..bytes.len()].copy_from_slice(bytes);
    // Header, then its extensions, then the backing file's name.
    let name_at = 72 + 16 + 8;
    put(0, b"QFI\xfb");
    put(4, &2u32.to_be_bytes());
    put(8, &(name_at as u64).to_be_bytes());
    put(16, &(name.len() as u32).to_be_bytes());
    put(20, &CLUSTER_BITS.to_be_bytes());
    put(24, &size.to_be_bytes());
    put(36, &(l1_entries as u32).to_be_bytes());
    put(40, &(l1 * CLUSTER).to_be_bytes());
    put(48, &(refcounts * CLUSTER).to_be_bytes());
    put(56, &1u32.to_be_bytes());
    put(72, &BACKING_FORMAT.to_be_bytes());
    put(76, &3u32.to_be_bytes());
    put(80, b"raw");
    put(name_at as u64, name);

    put(refcounts * CLUSTER, &(block * CLUSTER).to_be_bytes());
    for i in 0..clusters {
        put(block * CLUSTER + i * 2, &1u16.to_be_bytes());
    }
    for (n, table) in tables.iter().enumerate() {
        put(l1 * CLUSTER + table * 8, &(((l2 + n as u64) * CLUSTER) | COPIED).to_be_bytes());
    }
    for (n, (index, cluster)) in data.iter().enumerate() {
        let at = (first + n as u64) * CLUSTER;
        let table = tables.partition_point(|t| *t < index / ENTRIES) as u64;
        put((l2 + table) * CLUSTER + index % ENTRIES * 8, &(at | COPIED).to_be_bytes());
        put(at, cluster);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be(b: &[u8], at: u64, n: usize) -> u64 {
        b[at as usize..][..n].iter().fold(0, |v, x| (v << 8) | u64::from(*x))
    }

    /// Reads the guest's `len` bytes at `at` as QEMU would: from the overlay's cluster, else the base.
    fn read(image: &[u8], base: &[u8], at: u64, len: usize) -> Vec<u8> {
        (at..at + len as u64)
            .map(|p| {
                let l2 = be(image, be(image, 40, 8) + p / CLUSTER / ENTRIES * 8, 8) & !COPIED;
                let cluster = if l2 == 0 { 0 } else { be(image, l2 + p / CLUSTER % ENTRIES * 8, 8) & !COPIED };
                if cluster == 0 { base[p as usize] } else { image[(cluster + p % CLUSTER) as usize] }
            })
            .collect()
    }

    #[test]
    fn patched_bytes_read_back_over_the_base_and_nothing_else_changes() {
        let base: Vec<u8> = (0..5 * CLUSTER + 512).map(|i| (i % 251) as u8).collect();
        // Across a cluster's end, twice in one cluster, and in the short last one.
        let patch = vec![(2 * CLUSTER - 2, vec![1, 2, 3, 4]), (2 * CLUSTER + 100, vec![9; 8]), (5 * CLUSTER + 510, vec![7, 7])];
        let image = overlay(&mut io::Cursor::new(&base), Path::new("/i/system.img"), &patch).expect("overlay");
        let mut want = base.clone();
        for (at, b) in &patch {
            want[*at as usize..][..b.len()].copy_from_slice(b);
        }
        assert_eq!(read(&image, &base, 0, base.len()), want);
        // Three clusters of data and one L2 table after the header, the refcounts and the L1 table.
        assert_eq!(image.len() as u64, 8 * CLUSTER);
        assert_eq!((be(&image, 24, 8), be(&image, 16, 4)), (base.len() as u64, 13));
        assert_eq!(&image[be(&image, 8, 8) as usize..][..13], b"/i/system.img");
        let counts = be(&image, be(&image, 48, 8), 8);
        assert!((0..8).all(|i| be(&image, counts + i * 2, 2) == 1) && be(&image, counts + 16, 2) == 0);
    }

    /// A sparse stand-in for a disk of gigabytes: zeros of a given length.
    struct Zeros(u64, u64);
    impl Read for Zeros {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = (buf.len() as u64).min(self.0 - self.1);
            buf[..n as usize].fill(0);
            self.1 += n;
            Ok(n as usize)
        }
    }
    impl Seek for Zeros {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.1 = match to {
                SeekFrom::Start(n) => n,
                _ => self.0,
            };
            Ok(self.1)
        }
    }

    #[test]
    fn a_disk_of_gigabytes_gets_a_table_per_half_gigabyte_it_is_patched_in() {
        let far = 3 * CLUSTER * ENTRIES + 7;
        let image = overlay(&mut Zeros(4 << 30, 0), Path::new("/s"), &[(far, vec![5]), (1, vec![6])]).expect("overlay");
        let l1 = be(&image, 40, 8);
        let used: Vec<bool> = (0..be(&image, 36, 4)).map(|i| be(&image, l1 + i * 8, 8) != 0).collect();
        assert_eq!(used, [true, false, false, true, false, false, false, false]);
        let at = |p: u64| {
            let l2 = be(&image, l1 + p / CLUSTER / ENTRIES * 8, 8) & !COPIED;
            image[((be(&image, l2 + p / CLUSTER % ENTRIES * 8, 8) & !COPIED) + p % CLUSTER) as usize]
        };
        assert_eq!((at(far), at(far - 1), at(1)), (5, 0, 6));
    }

    #[test]
    fn a_patch_past_the_end_or_an_image_of_part_sectors_is_refused() {
        let go = |len: usize, at: u64| overlay(&mut io::Cursor::new(vec![0; len]), Path::new("/i"), &[(at, vec![1, 2])]);
        assert!(go(1024, 1022).is_ok());
        for (len, at) in [(1024, 1023), (1024, u64::MAX), (1000, 0), (0, 0)] {
            assert_eq!(go(len, at).expect_err("refused").kind(), io::ErrorKind::InvalidInput, "{len} {at}");
        }
    }

    /// QEMU's own reading of one, where its tools are installed: `EMU_QEMU_IMG=/path/to/qemu-img`.
    #[test]
    #[ignore = "needs qemu-img"]
    fn qemu_checks_and_reads_it() {
        let dir = sim_core::scratch::Scratch::new("emu-qcow2");
        let (base, over, flat) = (dir.join("base.img"), dir.join("o.qcow2"), dir.join("flat.img"));
        let mut bytes: Vec<u8> = (0..700 << 20).map(|i: u64| (i % 249) as u8).collect();
        std::fs::write(&base, &bytes).expect("base");
        let patch = vec![(CLUSTER - 3, vec![1; 9]), ((600 << 20) + 5, vec![2; 70_000])];
        let image = overlay(&mut std::fs::File::open(&base).expect("open"), &base, &patch).expect("overlay");
        std::fs::write(&over, image).expect("write");
        let tool = std::env::var("EMU_QEMU_IMG").expect("EMU_QEMU_IMG");
        let run = |args: &[&std::ffi::OsStr]| {
            let o = std::process::Command::new(&tool).args(args).output().expect("qemu-img");
            assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        };
        run(&["check".as_ref(), "-f".as_ref(), "qcow2".as_ref(), over.as_ref()]);
        run(&["convert".as_ref(), "-f".as_ref(), "qcow2".as_ref(), "-O".as_ref(), "raw".as_ref(), over.as_ref(), flat.as_ref()]);
        for (at, b) in &patch {
            bytes[*at as usize..][..b.len()].copy_from_slice(b);
        }
        assert!(std::fs::read(&flat).expect("flat") == bytes, "QEMU reads the patched disk");
    }
}
