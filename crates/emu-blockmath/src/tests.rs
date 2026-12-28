//! The properties `verify/Simee/Blockmath/Proofs.lean` proves, on sampled inputs.

use super::*;

/// The holes a scan of `zero` flags (one per block, from offset 0) punches, as `zero_runs` walks.
fn scan(zero: &[bool]) -> ([Punch; 8], usize) {
    let mut out = [Punch::Keep; 8];
    let mut n = 0;
    let mut run = None;
    let mut at = 0;
    for &z in zero {
        let (r, p) = scan_block(run, at, z);
        run = r;
        if p != Punch::Keep {
            out[n] = p;
            n += 1;
        }
        at += BLOCK;
    }
    if let Some(start) = run {
        let p = close_run(start, at);
        if p != Punch::Keep {
            out[n] = p;
            n += 1;
        }
    }
    (out, n)
}

#[test]
fn a_scan_punches_only_long_zero_runs() {
    let mut zero = [true; 40];
    zero[3] = false;
    zero[20] = false;
    let (holes, n) = scan(&zero);
    assert_eq!(n, 2);
    assert_eq!(holes[0], Punch::Hole { offset: 4 * BLOCK, len: 16 * BLOCK });
    assert_eq!(holes[1], Punch::Hole { offset: 21 * BLOCK, len: 19 * BLOCK });
    for p in &holes[..n] {
        let Punch::Hole { offset, len } = *p else { unreachable!() };
        assert!(len >= MIN_RUN_BLOCKS * BLOCK);
        for b in offset / BLOCK..(offset + len) / BLOCK {
            assert!(zero[b as usize], "block {b} is not zero");
        }
    }
}

#[test]
fn short_or_backward_runs_are_kept() {
    assert_eq!(close_run(0, 15 * BLOCK), Punch::Keep);
    assert_eq!(close_run(10, 5), Punch::Keep);
    assert_eq!(close_run(u64::MAX - 16 * BLOCK, u64::MAX), Punch::Hole { offset: u64::MAX - 16 * BLOCK, len: 16 * BLOCK });
}

#[test]
fn bits_are_byte_and_mask() {
    assert_eq!(bit(0), Bit { byte: 0, mask: 1 });
    assert_eq!(bit(13), Bit { byte: 1, mask: 32 });
    assert_eq!(bit(u64::MAX), Bit { byte: u64::MAX / 8, mask: 128 });
}

#[test]
fn group_spans_stay_inside_the_filesystem() {
    assert_eq!(group_span(1, 0, 8192, 20000), GroupSpan::Blocks { start: 1, count: 8192 });
    assert_eq!(group_span(1, 2, 8192, 20000), GroupSpan::Blocks { start: 16385, count: 3615 });
    assert_eq!(group_span(1, 3, 8192, 20000), GroupSpan::Past);
    assert_eq!(group_span(0, u64::MAX, 8192, u64::MAX), GroupSpan::Past);
    assert_eq!(group_span(5, 0, 8192, 5), GroupSpan::Past);
    assert_eq!(group_span(0, 1, 0, 100), GroupSpan::Past);
}

#[test]
fn a_free_run_starts_where_its_blocks_are_free() {
    let free = [true, false, true, true, false, true, true, true, true];
    let mut run = 0;
    let mut found = None;
    for (i, &f) in free.iter().enumerate() {
        match free_run(run, i as u64, f, 3) {
            FreeRun::Counting { run: r } => run = r,
            FreeRun::Found { first } => {
                found = Some(first);
                break;
            }
        }
    }
    assert_eq!(found, Some(5));
    assert_eq!(free_run(5, 2, true, 3), FreeRun::Counting { run: 0 });
    assert_eq!(free_run(u64::MAX, u64::MAX, true, 3), FreeRun::Counting { run: 0 });
}

#[test]
fn leaf_entries_must_follow_each_other_inside_the_filesystem() {
    assert_eq!(extent_len(32768), 32768);
    assert_eq!(extent_len(32769), 1);
    assert!(extent_unwritten(32769) && !extent_unwritten(32768));
    assert_eq!(extent_start(1, 2), (1 << 32) + 2);
    assert_eq!(leaf_run(0, 0, 4, 0, 100, 1000), LeafRun::Run { logical: 0, physical: 100, len: 4 });
    assert_eq!(leaf_run(4, 4, 32770, 0, 100, 1000), LeafRun::Run { logical: 4, physical: 0, len: 2 });
    assert_eq!(leaf_run(4, 3, 1, 0, 100, 1000), LeafRun::Corrupt, "overlaps the previous entry");
    assert_eq!(leaf_run(0, 0, 0, 0, 100, 1000), LeafRun::Corrupt, "empty");
    assert_eq!(leaf_run(0, 0, 0x8000, 0, 100, 1000), LeafRun::Corrupt, "past the end");
    assert_eq!(leaf_run(0, 0, 1, 0xFFFF, u32::MAX, 1000), LeafRun::Corrupt, "past the end");
    assert_eq!(leaf_run(0, 0, 1, 0, 999, 1000), LeafRun::Run { logical: 0, physical: 999, len: 1 });
}
