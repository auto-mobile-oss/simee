//! The values cases are made of: mostly those at an edge of something, since that is where an
//! implementation goes wrong.

use crate::layout::TOP_PAGE;
use crate::rng::Rng;

/// An integer: an edge of some operand size, a count around one, an address at the edge of what is
/// canonical, or random.
pub fn number(rng: &mut Rng) -> u64 {
    let value = match rng.below(16) {
        0 => 0,
        1 => u64::MAX,
        2 | 3 => {
            // 2^n and its neighbors.
            let near = rng.below(3).wrapping_sub(1);
            (1u64 << rng.below(64)).wrapping_add(near)
        }
        4 | 5 => {
            let size = rng.pick(&[8, 16, 32, 64]);
            let min = 1u64 << (size - 1);
            rng.pick(&[min, min - 1, min.wrapping_neg(), min << 1, (min << 1).wrapping_sub(1), min + 1])
        }
        6..=8 => rng.below(72),
        9 => rng.below(72).wrapping_neg(),
        10 => rng.pick(&[1 << 47, (1 << 47) - 1, !0 << 47, (!0u64 << 47) - 1, 1 << 32, 1 << 31]),
        // A byte or a word repeated: packed operands at their edges.
        11 => rng.pick(&[0x7f, 0x80, 0xff, 0x01]) * 0x0101_0101_0101_0101,
        12 => rng.pick(&[0x7fff, 0x8000, 0xffff, 0x0001]) * 0x0001_0001_0001_0001,
        _ => return rng.u64(),
    };
    // Often with other bits above the operand size.
    if rng.chance(20) { value & 0xffff_ffff | rng.u64() << 32 } else { value }
}

/// A shift or rotate count, or a bit number.
pub fn count(rng: &mut Rng) -> u64 {
    let around = rng.pick(&[8u64, 9, 16, 17, 32, 33, 64, 128]);
    match rng.below(4) {
        0 => rng.below(4),
        1 => around + rng.below(3) - 1,
        2 => rng.below(72),
        _ => rng.below(256),
    }
}

/// An `f32`, as its bits.
pub fn single(rng: &mut Rng) -> u32 {
    const EDGES: [f32; 14] = [
        0.0,
        1.0,
        0.5,
        1.5,
        2.5,
        f32::MIN_POSITIVE,
        f32::MAX,
        f32::INFINITY,
        f32::NAN,
        2_147_483_648.0,
        2_147_483_520.0,
        9_223_372_036_854_775_808.0,
        f32::EPSILON,
        3.0,
    ];
    let bits = match rng.below(8) {
        0..=3 => rng.pick(&EDGES).to_bits(),
        // Denormals, and a signaling NaN.
        4 => rng.pick(&[1, 0x7f_ffff, 0x40_0000, 0x7f80_0001, 0x7fa0_0000]),
        5 => (rng.below(2000) as f32 / 8.0).to_bits(),
        _ => rng.u64() as u32,
    };
    bits ^ (rng.below(2) as u32) << 31
}

/// An `f64`, as its bits.
pub fn double(rng: &mut Rng) -> u64 {
    const EDGES: [f64; 14] = [
        0.0,
        1.0,
        0.5,
        1.5,
        2.5,
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
        2_147_483_648.0,
        2_147_483_647.5,
        9_223_372_036_854_775_808.0,
        f32::MAX as f64,
        1e-310,
    ];
    let bits = match rng.below(8) {
        0..=3 => rng.pick(&EDGES).to_bits(),
        4 => rng.pick(&[1, 0xf_ffff_ffff_ffff, 0x7ff0_0000_0000_0001, 0x7ff4_0000_0000_0000]),
        5 => (rng.below(2000) as f64 / 8.0).to_bits(),
        // Around what an f32 holds.
        6 => f64::from(f32::from_bits(single(rng))).to_bits(),
        _ => rng.u64(),
    };
    bits ^ rng.below(2) << 63
}

/// An 80-bit x87 number: its sign, exponent and integer bit in every combination.
pub fn extended(rng: &mut Rng) -> [u8; 10] {
    let exponent = match rng.below(8) {
        0 => 0,
        1 => 0x7fff,
        2 => rng.pick(&[1, 0x7ffe, 0x3fff - 1022, 0x3fff - 1023, 0x3fff + 1023, 0x3fff + 1024]),
        3 | 4 => 0x3fff + rng.below(70),
        5 | 6 => 0x3fff - 8 + rng.below(16),
        _ => rng.below(0x8000),
    };
    let fraction = match rng.below(6) {
        0 => 0,
        1 => 1 << 62,
        2 => (1 << 63) - 1,
        3 => 1,
        _ => rng.u64() >> 1,
    };
    // The integer bit is set in every number a CPU makes, but for zeros and denormals.
    let integer = if rng.chance(90) { exponent != 0 } else { rng.chance(50) };
    let mut out = [0; 10];
    out[..8].copy_from_slice(&(fraction | u64::from(integer) << 63).to_le_bytes());
    out[8..].copy_from_slice(&(exponent as u16 | (rng.below(2) as u16) << 15).to_le_bytes());
    out
}

/// A 16-byte operand: integers, floats of either size, or random bits.
pub fn vector(rng: &mut Rng) -> [u8; 16] {
    let kind = rng.below(4);
    let mut out = [0; 16];
    for half in out.as_chunks_mut::<8>().0 {
        let bits = match kind {
            0 => u64::from(single(rng)) | u64::from(single(rng)) << 32,
            1 => double(rng),
            2 => number(rng),
            _ => rng.u64(),
        };
        half.copy_from_slice(&bits.to_le_bytes());
    }
    out
}

/// The address of an operand of `size` bytes: mostly in the data pages, and often across a page's end
/// into one that differs. `wide` allows addresses past 32 bits.
pub fn target(rng: &mut Rng, size: u64, wide: bool) -> u64 {
    let size = size.max(1);
    // Crossing `end`: at least one byte on each side when there are two.
    let across = |rng: &mut Rng, end: u64| end.wrapping_sub(1 + rng.below(size.max(2) - 1));
    match rng.below(100) {
        0..=51 => {
            let at = 0x4000 + rng.below(0x2000 - size.min(0x1000));
            if rng.chance(60) { at & !(size.next_power_of_two() - 1) } else { at }
        }
        52..=61 => across(rng, 0x5000),
        62..=66 => across(rng, 0x6000),
        67..=69 => 0x6000 + rng.below(0x1000),
        70..=72 => across(rng, 0x7000),
        73..=75 => across(rng, 0x4000),
        76..=78 => rng.pick(&[0, 0x3000, 0x7000, 0x9000, 0x1_0000]) + rng.below(0x1000),
        79..=81 => 0x8000 + rng.below(0x1000),
        82..=83 => across(rng, 0x9000),
        84..=86 => across(rng, 0x1_0000),
        87..=88 => 0xf000 + rng.below(0x1000 - size.min(0x800)),
        89..=90 => 0x1000 + rng.below(0x2000),
        _ if !wide => 0x4000 + rng.below(0x2000 - size.min(0x1000)),
        91..=93 => TOP_PAGE + rng.below(0x1000 - size.min(0x800)),
        94..=96 => across(rng, TOP_PAGE + 0x1000),
        97 => across(rng, 0xffff_8000_0000_0000),
        // The last bytes of the address space, and into the first.
        98 => across(rng, 0),
        _ => rng.u64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_reach_the_edges() {
        let mut rng = Rng::new(1);
        let seen: Vec<u64> = (0..20_000).map(|_| number(&mut rng)).collect();
        for edge in [0, 1, u64::MAX, 0x7f, 0x80, 0x7fff_ffff, 0x8000_0000, 1 << 63, (1 << 63) - 1, 31, 32, 63, 64, 0x0000_8000_0000_0000] {
            assert!(seen.contains(&edge), "{edge:#x}");
        }
    }

    #[test]
    fn targets_cross_each_page_end_and_stay_in_32_bits_when_asked() {
        let mut rng = Rng::new(2);
        let seen: Vec<u64> = (0..20_000).map(|_| target(&mut rng, 8, true)).collect();
        for end in [0x4000, 0x5000, 0x6000, 0x7000, 0x9000, 0x1_0000, TOP_PAGE + 0x1000, 0xffff_8000_0000_0000, 0] {
            for before in 1..8u64 {
                assert!(seen.contains(&u64::wrapping_sub(end, before)), "{before} bytes before {end:#x}");
            }
        }
        assert!((0..20_000).all(|_| target(&mut rng, 16, false) <= 0x1_1000));
    }
}
