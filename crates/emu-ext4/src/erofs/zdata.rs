//! Reading EROFS's compressed files (#2719): the logical-cluster index after the inode, as
//! Linux's `fs/erofs/zmap.c` maps it, and LZ4 physical clusters decompressed. API 36 and later
//! images keep `system_dlkm`'s modules this way (`mkfs.erofs -zlz4`: compact 2-byte indexes, big
//! physical clusters, LZ4 data right-aligned in its blocks).
//!
//! A file of `size` bytes has one index entry per logical cluster (`2^lclusterbits` bytes). A
//! HEAD entry starts an extent at `clusterofs` into its cluster, stored in a physical cluster
//! (`pblk`, one block, or the count a big-pcluster file keeps in the next entry); NONHEAD entries
//! continue it. An extent ends where the next HEAD starts, the last at the file's end. Compact
//! indexes pack entries with a shared block address per pack ([`compact`]); full ones are 8 bytes
//! each with their own.
//!
//! Read only, and LZ4 only: other algorithms, inline (tail-packed), interlaced and fragment
//! clusters are refused by name.

use std::io;

use super::{Editor, Inode, bad, lz4, u16_at, u32_at, unsupported};

/// `i_format`'s data layouts: full and compact indexes.
pub(super) const LAYOUT_COMPRESSED_FULL: u16 = 1;
pub(super) const LAYOUT_COMPRESSED_COMPACT: u16 = 3;

const ADVISE_COMPACTED_2B: u16 = 0x1;
const ADVISE_BIG_PCLUSTER_1: u16 = 0x2;
const ADVISE_BIG_PCLUSTER_2: u16 = 0x4;
/// Inline (tail-packed), interlaced and fragment clusters: not read here.
const ADVISE_UNREAD: u16 = 0x8 | 0x10 | 0x20;
/// A NONHEAD entry's `delta[0]` flag: the low bits are its extent's compressed block count.
const D0_CBLKCNT: u32 = 1 << 11;
const TYPE_PLAIN: u8 = 0;
const TYPE_HEAD1: u8 = 1;
const TYPE_NONHEAD: u8 = 2;
const TYPE_HEAD2: u8 = 3;
const ALG_LZ4: u8 = 0;
/// `LZ4_0PADDING`: compressed data ends its physical cluster, zeros before it.
pub(super) const INCOMPAT_LZ4_0PADDING: u32 = 0x1;
/// `FRAGMENTS` and `DEDUPE`: files may share clusters.
const INCOMPAT_SHARED: u32 = 0x20;

/// One index entry: its type and low bits (a HEAD's `clusterofs`, a NONHEAD's `delta[0]`), and
/// for a HEAD its physical block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Lcluster {
    pub kind: u8,
    pub lo: u32,
    pub pblk: u32,
}

/// One extent: where it starts in the file, its physical cluster and how it is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    pub logical: u64,
    pub pblk: u64,
    pub blocks: u64,
    pub kind: u8,
}

/// The `lobits`-bit value and 2-bit type at bit `pos` of `pack`.
fn bits(pack: &[u8], pos: usize, lobits: u32) -> (u32, u8) {
    let mut w = [0u8; 4];
    let from = (pos / 8).min(pack.len());
    let take = (pack.len() - from).min(4);
    w[..take].copy_from_slice(&pack[from..from + take]);
    let v = u32::from_le_bytes(w) >> (pos & 7);
    (v & ((1 << lobits) - 1), ((v >> lobits) & 3) as u8)
}

/// Entry `i` of a compact pack (`pack`: its bytes, the block address last), as
/// `unpack_compacted_index` reads it with a big-pcluster file's or a small one's block counting.
pub(super) fn compact(pack: &[u8], i: usize, lclusterbits: u32, big: bool) -> io::Result<Lcluster> {
    let vcnt = match pack.len() {
        8 => 2,
        32 => 16,
        n => return Err(bad(format!("a compact index pack of {n} bytes"))),
    };
    let lobits = lclusterbits.max(12);
    let encodebits = (pack.len() - 4) * 8 / vcnt;
    let at = |i: usize| bits(pack, encodebits * i, lobits);
    let (lo, kind) = at(i);
    if kind == TYPE_NONHEAD {
        return Ok(Lcluster { kind, lo, pblk: 0 });
    }
    // The pack's address is its first HEAD's block: count the blocks of the clusters before this one.
    let mut nblk = 0u32;
    let mut j = i as isize;
    while j > 0 {
        j -= 1;
        let (lo, kind) = at(j as usize);
        if !big {
            if kind == TYPE_NONHEAD {
                j -= lo as isize;
            }
            if j >= 0 {
                nblk += 1;
            }
            continue;
        }
        if kind == TYPE_NONHEAD {
            if lo & D0_CBLKCNT != 0 {
                j -= 1;
                nblk += lo & !D0_CBLKCNT;
            } else if lo <= 1 {
                return Err(bad("a big-pcluster index entry with delta 1 and no block count"));
            } else {
                j -= lo as isize - 2;
            }
            continue;
        }
        nblk += 1;
    }
    let base = u32_at(pack, pack.len() - 4);
    Ok(Lcluster { kind, lo, pblk: base.wrapping_add(nblk) })
}

/// Where logical cluster `lcn` of a compact index starting at byte `ebase` (absolute, the map
/// header included) is: its pack's offset and length, and its index in the pack. `total` is the
/// file's cluster count.
pub(super) fn compact_pos(ebase: u64, lcn: u64, total: u64, two_byte: bool) -> (u64, usize, usize) {
    let initial = ((32 - ebase % 32) / 4) & 7;
    let two = if two_byte && initial < total { (total - initial) / 16 * 16 } else { 0 };
    let (mut pos, mut lcn, mut shift) = (ebase, lcn, 2u32);
    if lcn >= initial {
        pos += initial * 4;
        lcn -= initial;
        if lcn < two {
            shift = 1;
        } else {
            pos += two * 2;
            lcn -= two;
        }
    }
    pos += lcn << shift;
    let pack = if shift == 2 { 8u64 } else { 32 };
    let start = pos / pack * pack;
    (start, pack as usize, ((pos - start) >> shift) as usize)
}

/// The extents of a file of `size` bytes whose index entries `entry(lcn)` reads, in order.
pub(super) fn extents(
    size: u64,
    lclusterbits: u32,
    advise: u16,
    mut entry: impl FnMut(u64) -> io::Result<Lcluster>,
) -> io::Result<Vec<Extent>> {
    let total = size.div_ceil(1 << lclusterbits);
    let mut out: Vec<Extent> = Vec::new();
    let mut next = if total > 0 { Some(entry(0)?) } else { None };
    for lcn in 0..total {
        let Some(e) = next.take() else { break };
        next = if lcn + 1 < total { Some(entry(lcn + 1)?) } else { None };
        if e.kind == TYPE_NONHEAD {
            if lcn == 0 {
                return Err(bad("a compressed file's first index entry isn't a HEAD"));
            }
            continue;
        }
        let big = advise & if e.kind == TYPE_HEAD2 { ADVISE_BIG_PCLUSTER_2 } else { ADVISE_BIG_PCLUSTER_1 } != 0;
        let blocks = match next {
            Some(n) if big && n.kind == TYPE_NONHEAD && n.lo & D0_CBLKCNT != 0 => u64::from(n.lo & !D0_CBLKCNT),
            _ => 1,
        };
        out.push(Extent { logical: (lcn << lclusterbits) + u64::from(e.lo), pblk: u64::from(e.pblk), blocks, kind: e.kind });
    }
    Ok(out)
}

/// An LZ4 block (`src`) decoded to its first `len` bytes (EROFS decodes a cluster partially when
/// an extent ends inside it). Fewer bytes than `len` is an error.
pub(super) fn lz4_block(src: &[u8], len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut i = 0usize;
    let corrupt = || bad("a corrupt LZ4 block in a compressed EROFS file");
    let length = |i: &mut usize, mut n: usize| -> io::Result<usize> {
        if n == 15 {
            loop {
                let b = *src.get(*i).ok_or_else(corrupt)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while out.len() < len && i < src.len() {
        let token = src[i];
        i += 1;
        let lit = length(&mut i, (token >> 4) as usize)?;
        out.extend_from_slice(src.get(i..i + lit).ok_or_else(corrupt)?);
        i += lit;
        if i >= src.len() || out.len() >= len {
            break;
        }
        let off = u16::from_le_bytes([*src.get(i).ok_or_else(corrupt)?, *src.get(i + 1).ok_or_else(corrupt)?]) as usize;
        i += 2;
        let m = length(&mut i, (token & 15) as usize)? + 4;
        if off == 0 || off > out.len() {
            return Err(corrupt());
        }
        // A crafted 0xFF run makes `m` about 255 times the bytes that encode it: never copy past
        // the `len` the extent decodes to, so a small image can't grow `out` without bound.
        let m = m.min(len - out.len());
        let from = out.len() - off;
        for k in 0..m {
            out.push(out[from + k]);
        }
    }
    if out.len() < len {
        return Err(bad(format!("an LZ4 block decoded to {} bytes of the {len} its extent holds", out.len())));
    }
    out.truncate(len);
    Ok(out)
}

/// A compressed file's extents, and what its map header says of how they are stored.
struct Map {
    extents: Vec<Extent>,
    size: u64,
    algs: u8,
}

impl Map {
    /// How many bytes of the file extent `k` holds.
    fn len(&self, k: usize) -> io::Result<usize> {
        let from = self.extents[k].logical;
        let end = self.extents.get(k + 1).map_or(self.size, |n| n.logical);
        end.checked_sub(from).map(|n| n as usize).ok_or_else(|| bad(format!("compressed extents out of order at byte {from}")))
    }
}

/// Where the compressed file `ino` of `ed` keeps its contents.
fn map(ed: &Editor, ino: &Inode) -> io::Result<Map> {
    let size = ino.size;
    // The map header, 8-byte aligned after the inode and its xattrs.
    let header_at = (ino.at + (ino.head + ino.xattrs) as u64).next_multiple_of(8);
    let h = ed.read_at(header_at, 8)?;
    let (advise, algs, cbits) = (u16_at(&h, 4), h[6], h[7]);
    if advise & ADVISE_UNREAD != 0 {
        return Err(unsupported(format!("EROFS compressed file with inline, interlaced or fragment clusters (advise {advise:#x})")));
    }
    let lclusterbits = ed.block.trailing_zeros() + u32::from(cbits & 7);
    if lclusterbits > 14 {
        return Err(unsupported(format!("EROFS logical clusters of 2^{lclusterbits} bytes")));
    }
    let ebase = header_at + 8;
    let total = size.div_ceil(1 << lclusterbits);
    let compact_layout = ino.layout() == LAYOUT_COMPRESSED_COMPACT;
    let entry = |lcn: u64| -> io::Result<Lcluster> {
        if compact_layout {
            let (start, len, i) = compact_pos(ebase, lcn, total, advise & ADVISE_COMPACTED_2B != 0);
            if len == 32 && lclusterbits > 12 {
                return Err(unsupported("EROFS compact 2-byte indexes of clusters over 4 KiB"));
            }
            let big = advise & ADVISE_BIG_PCLUSTER_1 != 0;
            compact(&ed.read_at(start, len)?, i, lclusterbits, big)
        } else {
            let e = ed.read_at(ebase + lcn * 8, 8)?;
            let (kind, clusterofs, u) = ((u16_at(&e, 0) & 3) as u8, u16_at(&e, 2), u32_at(&e, 4));
            Ok(match kind {
                TYPE_NONHEAD => Lcluster { kind, lo: u & 0xFFFF, pblk: 0 },
                _ => Lcluster { kind, lo: u32::from(clusterofs), pblk: u },
            })
        }
    };
    Ok(Map { extents: extents(size, lclusterbits, advise, entry)?, size, algs })
}

/// The `len` bytes of the file that extent `x` holds.
fn extent(ed: &Editor, x: &Extent, len: usize, algs: u8) -> io::Result<Vec<u8>> {
    let mut raw = ed.read_at(x.pblk * ed.block, (x.blocks * ed.block) as usize)?;
    match x.kind {
        TYPE_PLAIN if len > raw.len() => Err(bad("an uncompressed extent longer than its cluster")),
        TYPE_PLAIN => {
            raw.truncate(len);
            Ok(raw)
        }
        TYPE_HEAD1 | TYPE_HEAD2 => {
            let alg = if x.kind == TYPE_HEAD1 { algs & 15 } else { algs >> 4 };
            if alg != ALG_LZ4 {
                return Err(unsupported(format!("EROFS compression algorithm {alg} (LZ4 is read)")));
            }
            // Zeros before the data, within its first block, when the image pads that way.
            let pad = ed.incompat & INCOMPAT_LZ4_0PADDING != 0;
            let skip = if pad { raw.iter().take(ed.block as usize).take_while(|&&b| b == 0).count() } else { 0 };
            lz4_block(&raw[skip..], len)
        }
        other => Err(bad(format!("index entry type {other} heads an extent"))),
    }
}

/// The compressed file `ino` of `ed`, read whole.
pub(super) fn read(ed: &Editor, ino: &Inode) -> io::Result<Vec<u8>> {
    let map = map(ed, ino)?;
    let mut out = Vec::with_capacity(ino.size as usize);
    for (k, x) in map.extents.iter().enumerate() {
        if x.logical != out.len() as u64 {
            return Err(bad(format!("compressed extents out of order at byte {}", x.logical)));
        }
        out.extend(extent(ed, x, map.len(k)?, map.algs)?);
    }
    Ok(out)
}

/// Bytes and where they go.
type Placed = (u64, Vec<u8>);

/// The physical clusters that put `edits` (byte in the file, bytes) into the compressed file `ino`, each as long as it is now:
/// (byte in the filesystem, bytes). None when one with its changes doesn't fit where it was, however it is compressed.
pub(super) fn edited(ed: &Editor, ino: &Inode, edits: &[Placed]) -> io::Result<Option<Vec<Placed>>> {
    // Without the padding a block says nowhere how long it is, and with shared clusters another file may read the same one.
    if ed.incompat & INCOMPAT_LZ4_0PADDING == 0 || ed.incompat & INCOMPAT_SHARED != 0 {
        return Ok(None);
    }
    let map = map(ed, ino)?;
    let mut out = Vec::new();
    for (k, x) in map.extents.iter().enumerate() {
        let len = map.len(k)?;
        let end = x.logical + len as u64;
        let mut inside = edits.iter().filter(|(at, bytes)| *at < end && at + bytes.len() as u64 > x.logical).peekable();
        if inside.peek().is_none() {
            continue;
        }
        let mut data = extent(ed, x, len, map.algs)?;
        for (at, bytes) in inside {
            let (from, to) = ((*at).max(x.logical), (at + bytes.len() as u64).min(end));
            data[(from - x.logical) as usize..(to - x.logical) as usize].copy_from_slice(&bytes[(from - at) as usize..(to - at) as usize]);
        }
        let (at, room) = (x.pblk * ed.block, (x.blocks * ed.block) as usize);
        if x.kind == TYPE_PLAIN {
            out.push((at, data));
            continue;
        }
        let block = lz4::smallest(&data);
        // The zeros before a cluster's data end in its first block.
        if block.len() > room || room - block.len() >= ed.block as usize {
            return Ok(None);
        }
        let mut cluster = vec![0; room - block.len()];
        cluster.extend(block);
        out.push((at, cluster));
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Random and adversarial blocks (long 0xFF runs, offset 1, truncated tokens) decode to `Ok`
    /// or `Err`, never panic, and never grow past the `len` asked for.
    #[test]
    fn lz4_block_never_outgrows_len_on_crafted_input() -> io::Result<()> {
        // A literal, then a match at offset 1 whose length is a long 0xFF run: about 255 KiB
        // of output from 1 KiB of input, where only 64 bytes are asked for.
        let mut bomb = vec![0x1f, b'a', 0x01, 0x00];
        bomb.extend(std::iter::repeat_n(0xff, 1024));
        bomb.push(0);
        let out = lz4_block(&bomb, 64)?;
        assert_eq!(out, vec![b'a'; 64]);
        // `truncate` keeps the allocation: an uncapped match would have grown it to ~255 KiB.
        assert!(out.capacity() <= 64 + bomb.len(), "grew to {} bytes", out.capacity());
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for round in 0..20_000 {
            let n = (round % 64) + 1;
            let mut src = Vec::with_capacity(n);
            for _ in 0..n {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                src.push(if x.is_multiple_of(3) { 0xff } else { x as u8 });
            }
            let len = (x as usize >> 8) % 512 + 1;
            if let Ok(out) = lz4_block(&src, len) {
                assert_eq!(out.len(), len);
            }
        }
        Ok(())
    }

    /// A compact 4-byte pack (2 entries) or 2-byte pack (16): each entry's (type, low bits) at
    /// `encodebits` apart, the block address last.
    fn pack(entries: &[(u8, u32)], base: u32) -> Vec<u8> {
        let (vcnt, len) = if entries.len() == 2 { (2, 8) } else { (16, 32) };
        assert_eq!(entries.len(), vcnt);
        let encodebits = (len - 4) * 8 / vcnt;
        let mut acc = vec![0u8; len];
        for (i, (kind, lo)) in entries.iter().enumerate() {
            let v = lo | (u32::from(*kind) << 12);
            for k in 0..14 {
                if v >> k & 1 != 0 {
                    let bit = encodebits * i + k;
                    acc[bit / 8] |= 1 << (bit % 8);
                }
            }
        }
        acc[len - 4..].copy_from_slice(&base.to_le_bytes());
        acc
    }

    #[test]
    fn lz4_literals_and_overlapping_matches_decode_to_the_extents_length() {
        // "abc" then a match of 9 at offset 3: "abcabcabcabc", no trailing literals needed.
        let src = [0x35, b'a', b'b', b'c', 3, 0];
        assert_eq!(lz4_block(&src, 12).expect("block"), b"abcabcabcabc");
        // A partial decode stops at the extent's end.
        assert_eq!(lz4_block(&src, 5).expect("partial"), b"abcab");
        // A long literal run (15 + 255 + 3 = 273 bytes).
        let mut long = vec![0xF0, 255, 3];
        long.extend(std::iter::repeat_n(b'x', 273));
        assert_eq!(lz4_block(&long, 273).expect("long").len(), 273);
        assert!(lz4_block(&src, 13).is_err(), "short of the extent");
        assert!(lz4_block(&[0x10, b'a', 9, 0], 8).is_err(), "an offset before the start");
    }

    #[test]
    fn a_pack_counts_the_blocks_of_the_clusters_before_each_head() {
        // Small clusters: three HEADs (1 block each) then a NONHEAD.
        let p = pack(
            &[
                (1, 0),
                (1, 100),
                (0, 0),
                (2, 1),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
            ],
            50,
        );
        assert_eq!(compact(&p, 0, 12, false).expect("0"), Lcluster { kind: 1, lo: 0, pblk: 50 });
        assert_eq!(compact(&p, 1, 12, false).expect("1"), Lcluster { kind: 1, lo: 100, pblk: 51 });
        assert_eq!(compact(&p, 2, 12, false).expect("2"), Lcluster { kind: 0, lo: 0, pblk: 52 });
        assert_eq!(compact(&p, 3, 12, false).expect("3").kind, TYPE_NONHEAD);
        // Lcluster 4 follows a NONHEAD of delta 1, which belongs to lcluster 2's extent.
        assert_eq!(compact(&p, 4, 12, false).expect("4").pblk, 53);
    }

    #[test]
    fn a_big_pcluster_takes_its_block_count_from_the_entry_after_its_head() {
        // HEAD at 0 of 3 blocks (CBLKCNT in entry 1), its NONHEAD continues (delta 2), HEAD at 3.
        let p = pack(
            &[
                (1, 0),
                (2, D0_CBLKCNT | 3),
                (2, 2),
                (1, 7),
                (2, D0_CBLKCNT | 2),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
            ],
            10,
        );
        assert_eq!(compact(&p, 3, 12, true).expect("3"), Lcluster { kind: 1, lo: 7, pblk: 13 });
        assert_eq!(compact(&p, 5, 12, true).expect("5").pblk, 15);
        let xs = extents(16 * 4096 - 10, 12, ADVISE_BIG_PCLUSTER_1, |lcn| compact(&p, lcn as usize, 12, true)).expect("extents");
        assert_eq!(xs[0], Extent { logical: 0, pblk: 10, blocks: 3, kind: 1 });
        assert_eq!(xs[1], Extent { logical: 3 * 4096 + 7, pblk: 13, blocks: 2, kind: 1 });
        assert_eq!(xs[2], Extent { logical: 5 * 4096, pblk: 15, blocks: 1, kind: 1 });
        assert_eq!(xs.len(), 13);
    }

    #[test]
    fn four_byte_packs_take_two_entries_and_the_2b_area_starts_32_aligned() {
        let p = pack(&[(1, 0), (1, 5)], 9);
        assert_eq!(compact(&p, 1, 12, false).expect("1"), Lcluster { kind: 1, lo: 5, pblk: 10 });
        // An ebase 8 past a 32-byte boundary: 6 entries in 4-byte packs reach the next boundary.
        let ebase = 32 * 10 + 8;
        assert_eq!(compact_pos(ebase, 0, 40, true), (ebase, 8, 0));
        assert_eq!(compact_pos(ebase, 5, 40, true), (ebase + 16, 8, 1));
        assert_eq!(compact_pos(ebase, 6, 40, true), (32 * 11, 32, 0));
        assert_eq!(compact_pos(ebase, 21, 40, true), (32 * 11, 32, 15));
        // 6 + 32 in 2-byte packs; the last two in a 4-byte pack after them.
        assert_eq!(compact_pos(ebase, 38, 40, true), (32 * 11 + 64, 8, 0));
        // Without 2-byte packs, every entry is 4 bytes.
        assert_eq!(compact_pos(ebase, 7, 40, false), (ebase + 24, 8, 1));
        assert!(compact(&[0; 12], 0, 12, false).is_err());
    }

    #[test]
    fn a_file_must_start_with_a_head() {
        let e = extents(4096, 12, 0, |_| Ok(Lcluster { kind: TYPE_NONHEAD, lo: 1, pblk: 0 })).expect_err("nonhead first");
        assert!(e.to_string().contains("first index entry"));
        assert_eq!(extents(0, 12, 0, |_| unreachable!()).expect("empty"), vec![]);
    }
}
