extern crate std;
use super::*;
use std::vec::Vec;

/// Numbers with no pattern, the same on every run.
struct Mix(u64);
impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 ^ self.0 >> 29
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const ADDRESSES: [u64; 9] = [0, 0xfff, 0x1000, 0x7f12_3456_7ffd, 0x7fff_ffff_ffff, 1 << 47, 0xffff_8880_0000_0ffc, !0xfff, u64::MAX];

#[test]
fn the_check_passes_exactly_inside_the_page() {
    for tagged in ADDRESSES {
        for va in ADDRESSES.into_iter().flat_map(|a| [a, a ^ 0x1000, a ^ 1 << 63, a.wrapping_sub(7), tagged ^ 0x7f8]) {
            for size in [1, 2, 4, 8, 16, 512, 4096] {
                let limit = check_limit(size).expect("a size");
                let inside = va / PAGE == tagged / PAGE && va % PAGE + size as u64 <= PAGE;
                assert_eq!(check(page_tag(tagged), va, limit), inside.then_some((va % PAGE) as u32), "{tagged:#x} {va:#x} {size}");
            }
        }
    }
    assert_eq!((check_limit(0), check_limit(4097)), (None, None));
}

#[test]
fn an_empty_slot_refuses_every_address_that_uses_it() {
    for slots in [256u32, 512, 1024, 2048] {
        let mask = tlb_mask(slots).expect("a size");
        for page in (0..slots as u64).chain(ADDRESSES.map(|a| a / PAGE)) {
            for va in [page * PAGE, page * PAGE + 4095] {
                let at = tlb_offset(va, mask);
                assert_eq!(at, (page % slots as u64) as u32 * ENTRY);
                assert_eq!(check(empty_tag(at / ENTRY), va, 4095), None, "{slots} {va:#x}");
            }
        }
    }
    assert_eq!([0, 128, 300, 4096].map(tlb_mask), [None; 4]);
    // Why not all ones everywhere: the last page would match.
    assert_eq!(check(u64::MAX, u64::MAX - 7, 4096 - 8), Some(7));
}

#[test]
fn a_mask_has_the_lines_with_a_byte_in_the_range() {
    for at in (0..4096).step_by(7).chain([63, 64, 4032, 4095]) {
        for len in [0, 1, 2, 63, 64, 65, 200, 4095, 4096, 9000, u64::MAX] {
            let at = 0xffff_ffff_ffff_f000 + at;
            let mut want = 0;
            for line in 0..64 {
                let (from, to) = (line * LINE, line * LINE + LINE);
                let end = (at % PAGE).saturating_add(len);
                if at % PAGE < to && from < end && len > 0 {
                    want |= 1 << line;
                }
            }
            assert_eq!(line_mask(at, len), want, "{at:#x} {len}");
        }
    }
}

#[test]
fn a_displacement_reaches_or_is_refused() {
    for at in [0, 100, 0x7fff_fffc, 1 << 40] {
        for d in [i32::MIN as i64 - 1, i32::MIN as i64, -5, -4, 0, 1, i32::MAX as i64, i32::MAX as i64 + 1] {
            let Ok(to) = u64::try_from(at as i64 + 4 + d) else { continue };
            assert_eq!(displacement(at, to), i32::try_from(d).ok());
            assert_eq!(patch(at + 1, to + 1), None);
        }
    }
    assert_eq!(displacement(0, u64::MAX), None);
    for at in 0..8 {
        for opcode in 1..3 {
            let pad = align_padding(at, opcode);
            assert!(pad < 4 && (at + pad + opcode).is_multiple_of(4));
        }
    }
}

fn flags(m: &mut Mix) -> FlagsAt {
    let (a, size) = (m.below(16) as u8, 1 << m.below(4));
    let v = if m.below(2) == 0 { m.next() as i8 as i32 } else { m.next() as i32 };
    let b = if m.below(2) == 0 { Term::Reg(m.below(16) as u8) } else { Term::Imm(v) };
    match m.below(6) {
        0 => FlagsAt::Host,
        1 => FlagsAt::Saved,
        2 => FlagsAt::Compare { a, b, size },
        3 => FlagsAt::Test { a, b, size },
        4 => FlagsAt::Added { result: a, term: v, size },
        _ => FlagsAt::Logic { result: a, size },
    }
}

fn table(points: &[Point]) -> Vec<u8> {
    let (mut out, mut prev) = (Vec::new(), START);
    for &p in points {
        out.extend_from_slice(encode_point(prev, p).expect("a point").as_slice());
        prev = Previous::of(p);
    }
    out
}

#[test]
fn a_table_reads_back() {
    let mut m = Mix(1);
    for _ in 0..500 {
        let (mut points, mut host) = (Vec::new(), 0u32);
        for _ in 0..m.below(20) {
            host += if m.below(9) == 0 { m.below(1 << 20) } else { m.below(300) } as u32;
            let most = if m.below(2) == 0 { 40 } else { 65536 };
            points.push(Point { host, guest: m.below(most) as u16, flags: flags(&mut m) });
        }
        let bytes = table(&points);
        let (mut at, mut prev) = (0, START);
        for &p in &points {
            let (got, next) = next_point(&bytes, at, prev).expect("a point");
            assert_eq!(got, p);
            (at, prev) = (next, Previous::of(p));
        }
        assert_eq!(at, bytes.len());
        for p in &points {
            for h in [p.host, p.host + 1, p.host.saturating_sub(1)] {
                assert_eq!(find_point(&bytes, h), Ok(points.iter().rfind(|q| q.host <= h).copied()));
            }
        }
    }
}

#[test]
fn a_usual_point_takes_two_bytes() {
    let p = Point { host: 255, guest: 14, flags: FlagsAt::Host };
    assert_eq!(table(&[p]).len(), 2);
    let worst = Point { host: u32::MAX, guest: 0, flags: FlagsAt::Compare { a: 15, b: Term::Imm(i32::MIN), size: 8 } };
    assert_eq!(encode_point(Previous { host: 0, guest: 9 }, worst).expect("a point").as_slice().len(), 12);
}

#[test]
fn what_cannot_be_written_or_read_is_an_error() {
    let p = |flags| Point { host: 5, guest: 0, flags };
    let refused = |prev, p| encode_point(prev, p).err();
    assert_eq!(refused(Previous { host: 6, guest: 0 }, p(FlagsAt::Host)), Some(PointError::Backwards));
    assert_eq!(refused(START, p(FlagsAt::Logic { result: 16, size: 8 })), Some(PointError::BadRegister(16)));
    assert_eq!(refused(START, p(FlagsAt::Compare { a: 0, b: Term::Reg(16), size: 8 })), Some(PointError::BadRegister(16)));
    assert_eq!(refused(START, p(FlagsAt::Logic { result: 0, size: 3 })), Some(PointError::BadSize(3)));
    assert_eq!(find_point(&[0], 9), Err(PointError::Truncated));
    assert_eq!(find_point(&[7, 0, 0x80], 9), Err(PointError::BadRecord));
    assert_eq!(find_point(&[2, 0, 0, 16], 9), Err(PointError::BadRegister(16)));
    assert_eq!(next_point(&[0, 1], 0, Previous { host: u32::MAX, guest: 0 }), Err(PointError::TooFar));
    let mut m = Mix(2);
    for _ in 0..20_000 {
        let bytes: Vec<u8> = (0..m.below(30)).map(|_| m.next() as u8).collect();
        let _ = find_point(&bytes, m.next() as u32);
        let _ = next_point(&bytes, m.next() as usize, START);
    }
}

#[test]
fn placed_blocks_never_overlap_and_the_oldest_go_first() {
    let mut m = Mix(3);
    let mut regions = Regions::new(16 * 4096 + 5000).expect("large enough");
    // Oldest first.
    let mut live: Vec<(u32, u32)> = Vec::new();
    let mut evictions = 0;
    while evictions < 100 {
        let len = 1 + m.below(3000) as u32;
        match regions.place(len) {
            Placement::At(at) => {
                assert!(at % BLOCK_ALIGN == 0 && at + len <= 16 * 4096);
                assert_eq!(regions.region_of(at), regions.region_of(at + len - 1));
                assert!(live.iter().all(|&(a, l)| a + l <= at || at + len <= a));
                live.push((at, len));
            }
            Placement::Full => {
                evictions += 1;
                let gone = regions.evict();
                assert_eq!(regions.region_of(live[0].0), gone);
                let kept = live.iter().position(|b| regions.region_of(b.0) != gone).expect("15 regions stay");
                live.drain(..kept);
                assert!(live.iter().all(|b| regions.region_of(b.0) != gone));
            }
            Placement::Never => panic!("{len} fits"),
        }
    }
}

#[test]
fn regions_refuse_what_never_fits() {
    assert!(Regions::new(65535).is_none());
    let mut r = Regions::new(256 << 20).expect("large enough");
    assert_eq!((r.region_size(), r.place(0), r.place((16 << 20) + 1)), (16 << 20, Placement::Never, Placement::Never));
    for region in 0..16 {
        assert_eq!(r.place(16 << 20), Placement::At(region << 24));
    }
    assert_eq!((r.place(1), r.evict(), r.place(1)), (Placement::Full, 0, Placement::At(0)));
    let mut top = Regions::new(u32::MAX).expect("large enough");
    for _ in 0..16 {
        assert!(matches!(top.place(top.region_size()), Placement::At(_)));
    }
    let mut empty = Regions::new(65536).expect("large enough");
    assert_eq!((empty.evict(), empty.place(4096)), (0, Placement::At(0)));
}

/// Several vCPUs, each with its own chunk, against the ranges themselves. The regions are 17 pages: a chunk and a short one.
#[test]
fn chunks_of_several_vcpus_never_overlap() {
    let mut m = Mix(7);
    let mut regions = Regions::new(16 * 17 * 4096).expect("large enough");
    assert_eq!((regions.region_size(), regions.chunks_each()), (17 * 4096, 2));
    let mut mine = [Chunk::EMPTY; 5];
    // Oldest first, and where every block is.
    let mut chunks: Vec<(u32, u32)> = Vec::new();
    let mut blocks: Vec<(u32, u32)> = Vec::new();
    let (mut evictions, mut short) = (0, 0);
    while evictions < 100 {
        let (cpu, len) = (m.below(5) as usize, 1 + m.below(6000) as u32);
        let Some(at) = mine[cpu].place(len) else {
            match regions.chunk(len) {
                Taken::Chunk(c) => {
                    let at = c.place(len).expect("it was asked for with this length");
                    let end = at + c.left();
                    assert!(end <= 16 * 17 * 4096 && c.left() <= CHUNK && regions.region_of(at) == regions.region_of(end - 1));
                    assert!(chunks.iter().all(|&(a, e)| e <= at || end <= a));
                    assert!(chunks.iter().all(|&(a, _)| regions.chunk_of(a) != regions.chunk_of(at)));
                    assert!(regions.chunk_of(at) == regions.chunk_of(end - 1) && regions.chunk_of(at) < 32);
                    chunks.push((at, end));
                    short += u32::from(c.left() < CHUNK);
                    mine[cpu] = c;
                }
                Taken::Full => {
                    evictions += 1;
                    let gone = regions.evict();
                    assert_eq!(regions.region_of(chunks[0].0), gone);
                    chunks.retain(|c| regions.region_of(c.0) != gone);
                    blocks.retain(|b| regions.region_of(b.0) != gone);
                    for c in &mut mine {
                        if c.left() > 0 && regions.region_of(c.place(1).expect("room")) == gone {
                            *c = Chunk::EMPTY;
                        }
                    }
                }
                Taken::Never => panic!("{len} fits"),
            }
            continue;
        };
        assert_eq!(mine[cpu].place(len), Some(at), "nothing was taken yet");
        assert!(at % BLOCK_ALIGN == 0 && chunks.iter().any(|&(a, e)| a <= at && at + len <= e));
        assert!(blocks.iter().all(|&(a, l)| a + l <= at || at + len <= a));
        // One in four isn't published.
        if m.below(4) > 0 {
            mine[cpu].keep(len);
            blocks.push((at, len));
        }
    }
    assert!(short > 50, "{short} short chunks");
}

#[test]
fn chunks_refuse_what_never_fits() {
    let mut r = Regions::new(256 << 20).expect("large enough");
    assert_eq!(r.chunks_each(), 256);
    assert!(matches!((r.chunk(0), r.chunk(CHUNK + 1)), (Taken::Never, Taken::Never)));
    for n in 0..4096 {
        let Taken::Chunk(c) = r.chunk(1) else { panic!("room for chunk {n}") };
        assert_eq!((c.place(CHUNK), r.chunk_of(n * CHUNK)), (Some(n * CHUNK), n));
    }
    assert!(r.is_full() && matches!(r.chunk(1), Taken::Full));
    let mut small = Regions::new(65536).expect("large enough");
    assert!(matches!(small.chunk(4097), Taken::Never));
    assert!(matches!(small.chunk(1), Taken::Chunk(c) if c.left() == 4096));
    let mut top = Regions::new(u32::MAX).expect("large enough");
    let most = 16 * top.chunks_each();
    for _ in 0..most {
        assert!(matches!(top.chunk(1), Taken::Chunk(_)));
    }
    assert!(most <= 65536 && matches!(top.chunk(1), Taken::Full));
    let mut c = Chunk::EMPTY;
    assert_eq!((c.place(1), c.left()), (None, 0));
    c.keep(1);
    assert_eq!(c.left(), 0);
}
