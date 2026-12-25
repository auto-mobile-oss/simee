//! The properties `verify/Simee/Erofsmath/Proofs.lean` proves, on sampled inputs.

use super::*;

const EDGES: [u64; 9] = [0, 1, 31, 32, 4095, 4096, 65536, u64::MAX - 1, u64::MAX];

#[test]
fn block_sizes_are_4k_to_64k() {
    for bits in 0..=255u8 {
        assert_eq!(block_size(bits), if (12..=16).contains(&bits) { Some(1u64 << bits) } else { None });
    }
}

#[test]
fn the_layout_stays_inside_the_image() {
    let l = layout(12, 10, 1, 2, 1 << 20, 0, u64::MAX).expect("layout");
    assert_eq!((l.block, l.meta, l.xattr_area, l.next, l.end), (4096, 4096, 8192, 10, 256));
    // New blocks start at the filesystem's end or the free range's start, rounded up.
    assert_eq!(layout(12, 10, 1, 0, 1 << 20, 41000, 1 << 20).expect("layout").next, 11);
    assert_eq!(layout(12, 10, 1, 0, 1 << 20, 0, 70000).expect("layout").end, 17);
    // Blocks past the image, a metadata area past it, an unedited block size.
    assert_eq!(layout(12, 257, 1, 0, 1 << 20, 0, 0), None);
    assert_eq!(layout(12, 1, 256, 0, 1 << 20, 0, 0), None);
    assert_eq!(layout(11, 1, 1, 0, 1 << 20, 0, 0), None);
    // A free range at the end of the address space doesn't overflow.
    let l = layout(16, u32::MAX, u32::MAX, u32::MAX, u64::MAX, u64::MAX, u64::MAX).expect("layout");
    assert!(l.next as u128 * l.block as u128 >= u32::MAX as u128 * l.block as u128);
    assert!(l.end as u128 * l.block as u128 <= u64::MAX as u128);
    for len in EDGES {
        for fs in EDGES {
            for bits in [12u8, 16] {
                if let Some(l) = layout(bits, u32::MAX, u32::MAX, 7, len, fs, fs) {
                    assert!(l.next as u128 * l.block as u128 >= u32::MAX as u128 * l.block as u128);
                    assert!(l.end as u128 * l.block as u128 <= len as u128);
                    assert!(l.meta < len);
                }
            }
        }
    }
}

#[test]
fn an_inode_slot_is_32_bytes_from_meta_and_its_header_is_inside() {
    assert_eq!(inode_at(0, 4096, 8192), Some(4096));
    assert_eq!(inode_at(2, 4096, 8192), Some(4160));
    assert_eq!(inode_at(2, 4096, 4224), Some(4160));
    assert_eq!(inode_at(2, 4096, 4223), None);
    for nid in EDGES {
        for meta in EDGES {
            for len in EDGES {
                if let Some(at) = inode_at(nid, meta, len) {
                    assert_eq!(at as u128, nid as u128 * 32 + meta as u128);
                    assert!(at as u128 + 64 <= len as u128);
                }
            }
        }
    }
}

#[test]
fn an_inode_slot_that_would_wrap_is_refused() {
    // The last slot before the end of the address space: `at + 64` wraps.
    let meta = 4096;
    let nid = (u64::MAX - meta) / 32;
    assert_eq!(inode_at(nid, meta, u64::MAX), None);
}

#[test]
fn a_new_inode_number_names_its_block() {
    assert_eq!(new_nid(10, 4096, 4096), Some(9 * 128));
    assert_eq!(new_nid(0, 4096, 4096), None);
    assert_eq!(new_nid(u64::MAX, 4096, 0), None);
    for at in [1u64, 2, 9, 100, 1 << 40] {
        for (block, meta) in [(4096u64, 4096u64), (65536, 0), (8192, 8192 * 3)] {
            if let Some(nid) = new_nid(at, block, meta) {
                assert_eq!(inode_at(nid, meta, u64::MAX), Some(at * block));
            }
        }
    }
}

#[test]
fn a_range_is_inside_when_it_ends_inside() {
    assert_eq!(read_range(10, 5, 15), Some(15));
    assert_eq!(read_range(10, 6, 15), None);
    assert_eq!(read_range(u64::MAX, 1, u64::MAX), None);
    assert_eq!(read_range(u64::MAX, 0, u64::MAX), Some(u64::MAX));
}

#[test]
fn a_read_is_covered_by_the_slices_of_the_blocks_it_spans() {
    for (off, n) in [(0u64, 1u64), (5, 10), (4090, 20), (4096, 4096), (4095, 4098), (100, 12000)] {
        let block = 4096;
        let (first, last) = block_range(off, n, block).expect("range");
        assert_eq!((first, last), (off / block, (off + n - 1) / block));
        let mut covered = 0;
        for b in first..=last {
            let s = staged_piece(b, off, n, block).expect("piece");
            assert!(s.at + s.len <= n && s.within + s.len <= block);
            assert_eq!(b * block + s.within, off + s.at);
            assert_eq!(s.at, covered);
            covered += s.len;
        }
        assert_eq!(covered, n);
        // A block outside the read gives nothing.
        assert_eq!(staged_piece(last + 1, off, n, block), None);
        if first > 0 {
            assert_eq!(staged_piece(first - 1, off, n, block), None);
        }
    }
    assert_eq!(block_range(0, 0, 4096), None);
    assert_eq!(block_range(u64::MAX, 2, 4096), None);
    assert_eq!(staged_piece(u64::MAX, 0, 1, 4096), None);
}

#[test]
fn a_write_walks_blocks_without_leaving_them_or_the_image() {
    let (block, len) = (4096u64, 1u64 << 20);
    for (off, total) in [(0u64, 1u64), (1024, 128), (4090, 20), (4096, 8192), (1000, 10000)] {
        let mut pos = 0;
        while pos < total {
            let p = write_piece(off, pos, total, block, len).expect("piece");
            assert!(p.len > 0 && p.within + p.len <= block && p.len <= total - pos);
            assert_eq!(p.block * block + p.within, off + pos);
            assert!((p.block + 1) * block <= len);
            pos += p.len;
        }
        assert_eq!(pos, total);
    }
    // Past the image, a partial last block, a wrapped cursor, a cursor at the end.
    assert_eq!(write_piece(len, 0, 1, block, len), None);
    assert_eq!(write_piece(len - 1, 0, 1, block, len - 1), None);
    assert_eq!(write_piece(u64::MAX, 1, 2, block, u64::MAX), None);
    assert_eq!(write_piece(0, 4, 4, block, len), None);
    assert_eq!(write_piece(0, 0, 4, 0, len), None);
}

#[test]
fn allocation_takes_blocks_between_next_and_end() {
    assert_eq!(alloc_range(10, 3, 13), Some(13));
    assert_eq!(alloc_range(10, 4, 13), None);
    assert_eq!(alloc_range(u64::MAX, 1, u64::MAX), None);
    assert_eq!(data_block(10, 0, 3), Some(11));
    assert_eq!(data_block(10, 2, 3), Some(13));
    assert_eq!(data_block(10, 3, 3), None);
    assert_eq!(data_block(u64::MAX, 0, 1), None);
}

#[test]
fn a_new_inode_keeps_its_header_in_its_block() {
    assert_eq!(new_inode(100, 100, 4096), Some(NewInode { inline: true, data_blocks: 0 }));
    assert_eq!(new_inode(100, 3996, 4096), Some(NewInode { inline: true, data_blocks: 0 }));
    assert_eq!(new_inode(100, 3997, 4096), Some(NewInode { inline: false, data_blocks: 1 }));
    assert_eq!(new_inode(100, 8193, 4096), Some(NewInode { inline: false, data_blocks: 3 }));
    assert_eq!(new_inode(100, 0, 4096), Some(NewInode { inline: true, data_blocks: 0 }));
    assert_eq!(new_inode(4097, 0, 4096), None);
    assert_eq!(new_inode(4096, u64::MAX, 4096).map(|n| n.inline), Some(false));
}

#[test]
fn header_and_xattr_lengths() {
    assert_eq!((head_len(0), head_len(1), head_len(0xFFFE), head_len(0xFFFF)), (32, 64, 32, 64));
    assert_eq!((xattr_len(0), xattr_len(1), xattr_len(2), xattr_len(u16::MAX)), (0, 12, 16, 12 + 65534 * 4));
}

#[test]
fn an_inline_tail_is_after_whole_blocks_and_inside_one_block() {
    let t = inline_tail(4096, 32, 20, 5000, 4096).expect("tail");
    assert_eq!((t.full, t.tail_at, t.len), (4096, 4148, 904));
    let t = inline_tail(4096, 32, 20, 0, 4096).expect("tail");
    assert_eq!((t.full, t.len), (0, 0));
    // The tail would run into the next block.
    assert_eq!(inline_tail(4096, 32, 20, 4096 - 52 + 1, 4096), None);
    assert_eq!(inline_tail(u64::MAX, 32, 20, 1, 4096), None);
    assert_eq!(inline_tail(0, 0, 0, 1, 0), None);
    for size in [0u64, 1, 4095, 4096, 4097, 1 << 40, u64::MAX] {
        for at in [0u64, 4096, 4096 + 1952, u64::MAX - 100] {
            if let Some(t) = inline_tail(at, 64, 0, size, 4096) {
                assert_eq!(t.full + t.len, size);
                assert_eq!(t.full % 4096, 0);
                assert!(t.tail_at % 4096 + t.len <= 4096);
            }
        }
    }
}

#[test]
fn data_and_shared_xattr_addresses() {
    assert_eq!(data_start(u32::MAX, 65536), Some(u32::MAX as u64 * 65536));
    assert_eq!(data_start(2, u64::MAX), None);
    assert_eq!(data_start(0, u64::MAX), Some(0));
    assert_eq!(shared_xattr_at(8192, 3), Some(8204));
    assert_eq!(shared_xattr_at(u64::MAX, 1), None);
}

#[test]
fn xattr_ids_and_entries_stay_in_the_body() {
    assert_eq!(shared_id(0, 16), Some(12));
    assert_eq!(shared_id(1, 16), None);
    assert_eq!(shared_id(1, 20), Some(16));
    assert_eq!(shared_id(u64::MAX, u64::MAX), None);
    assert_eq!(xattr_entry_len(7, 8), 20);
    assert_eq!(xattr_entry_len(0, 0), 4);
    assert_eq!(xattr_entry_len(255, u16::MAX), (4 + 255 + 65535 + 3) / 4 * 4);
    assert_eq!(inline_entry(12, 32, 7, 8), Some(32));
    assert_eq!(inline_entry(12, 31, 7, 8), None);
    assert_eq!(inline_entry(u64::MAX, u64::MAX, 7, 8), None);
}

#[test]
fn directory_blocks() {
    assert_eq!(dir_entries(12, 4096), Some(1));
    assert_eq!(dir_entries(36, 4096), Some(3));
    assert_eq!(dir_entries(0, 4096), None);
    assert_eq!(dir_entries(13, 4096), None);
    assert_eq!(dir_entries(4092, 4096), Some(341));
    assert_eq!(dir_entries(4096, 4096), None);
    assert!(dir_name_span(24, 24, 30, 4096));
    assert!(!dir_name_span(24, 23, 30, 4096));
    assert!(!dir_name_span(24, 31, 30, 4096));
    assert!(!dir_name_span(24, 24, 4097, 4096));
    assert_eq!(dir_step(0, 1, 4096), DirStep::Fits { used: 13 });
    assert_eq!(dir_step(4000, 100, 4096), DirStep::NewBlock { used: 112 });
    assert_eq!(dir_step(0, 4085, 4096), DirStep::TooBig);
    assert_eq!(dir_step(0, 4084, 4096), DirStep::Fits { used: 4096 });
    assert_eq!(dir_step(0, u64::MAX, 4096), DirStep::TooBig);
    assert_eq!(dir_step(u64::MAX, 1, 4096), DirStep::NewBlock { used: 13 });
}

#[test]
fn a_directory_name_offset_is_exact_in_16_bits() {
    assert_eq!(dir_name_at(36, 5, 4096), Some(36));
    assert_eq!(dir_name_at(4092, 5, 4096), None);
    // The last name of a 64 KiB block can't start at 65536, which 16 bits would write as 0.
    assert_eq!(dir_name_at(65536, 0, 65536), None);
    assert_eq!(dir_name_at(65535, 1, 65536), Some(65535));
    assert_eq!(dir_name_at(u64::MAX, 2, 65536), None);
}

/// Packing entries as `pack_dir` does: every block's dirents and names end inside it.
#[test]
fn packing_keeps_each_block_within_its_size() {
    for block in [4096u64, 65536] {
        let mut used = 0;
        let mut blocks = 1;
        for len in (0..5000u64).map(|i| i % 300) {
            match dir_step(used, len, block) {
                DirStep::Fits { used: u } => used = u,
                DirStep::NewBlock { used: u } => {
                    used = u;
                    blocks += 1;
                }
                DirStep::TooBig => unreachable!(),
            }
            assert!(used <= block);
        }
        assert!(blocks > 1);
    }
}
