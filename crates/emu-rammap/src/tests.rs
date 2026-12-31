use super::*;

const LOW: u64 = 0x8000;
const RAM: Ram = Ram { base: 0x1_0000, len: 0x1_4000, hole_start: LOW, hole_end: 0x1_0000 };
const EDGES: [u64; 14] = [
    0,
    1,
    0xfff,
    0x1000,
    0x3fff,
    0x4000,
    0xf_ffff,
    0x10_0000,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x1_0000_0000,
    u64::MAX - 1,
    u64::MAX,
];

fn is_ram(ram: Ram, a: u128) -> bool {
    let (base, len) = (u128::from(ram.base), u128::from(ram.len));
    a >= base && a < base + len && !(u128::from(ram.hole_start)..u128::from(ram.hole_end)).contains(&(a - base))
}

#[test]
fn a_range_is_taken_exactly_when_every_byte_is_ram() {
    for addr in (0xf000..0x2_6000).step_by(0x7ff) {
        for n in [1u64, 2, 0x1000, 0x7fff, 0x8000, 0x8001, 0x1_4000] {
            let whole = (0..n).all(|i| is_ram(RAM, u128::from(addr) + u128::from(i)));
            assert_eq!(ram_offset(RAM, addr, n), whole.then(|| addr - RAM.base), "{addr:#x}+{n:#x}");
        }
    }
    for addr in EDGES {
        for n in EDGES {
            let got = ram_offset(RAM, addr, n);
            assert!(got.is_none() || n == 0 || is_ram(RAM, u128::from(addr) + u128::from(n) - 1), "{addr:#x}+{n:#x}");
        }
    }
}

#[test]
fn ram_without_a_hole_is_one_piece() {
    let ram = Ram { base: 0x4000, len: 0x8000, hole_start: u64::MAX, hole_end: u64::MAX };
    assert_eq!(ram_offset(ram, 0x4000, 0x8000), Some(0));
    assert_eq!(ram_offset(ram, 0xbfff, 1), Some(0x7fff));
    assert_eq!(ram_offset(ram, 0xc000, 0), Some(0x8000), "nothing, at the end");
    assert_eq!(ram_offset(ram, 0xc000, 1), None);
    assert_eq!(ram_offset(ram, 0x3fff, 1), None);
}

#[test]
fn a_split_wants_two_pieces_in_order() {
    let ram = split(0, LOW, 0x1_0000, 0x4000).expect("split");
    assert_eq!((ram.len, ram.hole_start, ram.hole_end), (0x1_4000, LOW, 0x1_0000));
    for (base, low, high_base, high) in [
        (0, 0, 0x1_0000, 0x4000),
        (0, LOW, 0x1_0000, 0),
        (0, LOW, LOW, 0x4000),
        (0x2_0000, LOW, 0x1_0000, 0x4000),
        (0, LOW + 1, 0x1_0000, 0x4000),
        (0, LOW, 0x1_0000, !0x3fff),
    ] {
        assert!(split(base, low, high_base, high).is_none(), "{base:#x} {low:#x} {high_base:#x} {high:#x}");
    }
}

#[test]
fn the_map_is_in_order_and_adds_up() {
    for ram in [MIN_RAM, 0x4000_0000, LOW_RAM_END, LOW_RAM_END + PAGE, 8 << 30] {
        let map = e820(ram).expect("map");
        for w in map.windows(2) {
            assert!(w[0].addr + w[0].size <= w[1].addr, "{ram:#x}");
        }
        let total: u64 = map.iter().filter(|e| matches!(e.kind, Kind::Ram)).map(|e| e.size).sum();
        assert_eq!(total, ram - (KERNEL_MIN_ADDR - LEGACY_HOLE), "{ram:#x}");
        assert_eq!(map[4].size, ram.saturating_sub(LOW_RAM_END));
    }
    for bad in [0, MIN_RAM - PAGE, MIN_RAM + 1, u64::MAX - 0xfff] {
        assert!(e820(bad).is_none(), "{bad:#x}");
    }
}

#[test]
fn whatever_the_header_says_nothing_overlaps() {
    let ram = 0x9000_0000;
    let kernels = [(0, 0), (0x100_0000, 0x1000), (0x1000, 0x200_0000), (u64::MAX, u32::MAX)];
    let mut placed = 0;
    for preferred in EDGES {
        for alignment in [0, 1, 0x1000, 0x20_0000, u32::MAX] {
            for (relocatable, linked) in [(true, 0), (false, 0), (false, 0x10_0000), (false, u32::MAX)] {
                let Some(load) = load_addr(relocatable, preferred, alignment, linked) else { continue };
                assert!(load >= KERNEL_MIN_ADDR);
                for (image, init) in kernels {
                    let Some(end) = kernel_end(load, kernel_need(image, init), ram) else { continue };
                    assert!(end >= load + image && end >= load + u64::from(init) && end <= LOW_RAM_END);
                    for (size, max) in EDGES.iter().flat_map(|s| [0, 0x1000, 0x7fff_ffff, u32::MAX].map(|m| (*s, m))) {
                        let Some(at) = initrd_addr(size, end, max, ram) else { continue };
                        assert!(at >= end && at + size <= LOW_RAM_END && at + size <= u64::from(max) + 1 && at % PAGE == 0);
                        placed += 1;
                    }
                }
            }
        }
    }
    assert!(placed > 0);
}

#[test]
fn a_real_kernel_goes_where_its_header_asks() {
    assert_eq!(load_addr(true, 0x100_0000, 0x20_0000, 0x10_0000), Some(0x100_0000));
    assert_eq!(load_addr(true, 0x100_0001, 0x20_0000, 0x10_0000), Some(0x120_0000));
    assert_eq!(load_addr(true, u64::MAX, 0x20_0000, 0), None, "no such address");
    assert_eq!(kernel_end(0x100_0000, 0x180_0000, 2 << 30), Some(0x280_0000));
    assert_eq!(initrd_addr(0x12_3456, 0x280_0000, 0x7fff_ffff, 2 << 30), Some(0x7fed_c000));
}

#[test]
fn a_stub_page_is_a_ram_page_in_a_window_and_never_the_stubs_region() {
    let ram = split(0x4000_0000, 0x10_0000, 0x1_0000_0000, 0x10_0000).expect("split");
    let base = 1u64 << 40;
    let windows = Windows { low_top: base - 0x20_0000, high_bottom: base + (1 << 32), high_top: (1 << 48) - 0x20_0000 };
    let edges = [
        0,
        1,
        PAGE,
        0x4000_0000,
        0x400f_f000,
        0x4010_0000,
        0x1_0000_0000,
        0x1_000f_f000,
        0x1_0010_0000,
        windows.low_top,
        windows.low_top + PAGE,
        base,
        base + (1 << 32) - PAGE,
        windows.high_bottom,
        windows.high_top,
        windows.high_top + PAGE,
        u64::MAX - PAGE + 1,
        u64::MAX,
    ];
    let mut accepted = 0;
    for va in edges {
        for pa in edges {
            let Some(off) = stub_page(ram, windows, va, pa) else { continue };
            accepted += 1;
            assert!(va % PAGE == 0 && (va <= windows.low_top || (va >= windows.high_bottom && va <= windows.high_top)));
            assert_eq!(off, pa - ram.base);
            assert_eq!(ram_offset(ram, pa, PAGE), Some(off));
        }
    }
    assert!(accepted > 0);
}
