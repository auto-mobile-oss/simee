//! The CRC32 instructions' arithmetic (Arm ARM C6, `CRC32`, `CRC32C`): the bit-reflected CRC of a
//! register's low bytes into a 32-bit sum, a table lookup for each byte in place of eight shifts.

/// The two polynomials, bit-reflected: CRC-32 (IEEE 802.3) and CRC-32C (Castagnoli).
pub(crate) const IEEE: u32 = 0xedb8_8320;
pub(crate) const CASTAGNOLI: u32 = 0x82f6_3b78;

const fn table(polynomial: u32) -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut sum = i as u32;
        let mut bit = 0;
        while bit < 8 {
            sum = (sum >> 1) ^ (polynomial & 0u32.wrapping_sub(sum & 1));
            bit += 1;
        }
        table[i] = sum;
        i += 1;
    }
    table
}

static IEEE_TABLE: [u32; 256] = table(IEEE);
static CASTAGNOLI_TABLE: [u32; 256] = table(CASTAGNOLI);

/// CRC of the low `count` bytes of `value` (least significant first) into `sum`, with `polynomial`
/// one of [`IEEE`] and [`CASTAGNOLI`].
pub(crate) fn crc(polynomial: u32, sum: u32, value: u64, count: u32) -> u32 {
    let table = if polynomial == IEEE { &IEEE_TABLE } else { &CASTAGNOLI_TABLE };
    let mut sum = sum;
    for byte in value.to_le_bytes().iter().take(count as usize) {
        sum = (sum >> 8) ^ table[usize::from((sum as u8) ^ *byte)];
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::{CASTAGNOLI, IEEE, crc};

    /// The definition, a bit at a time.
    fn bitwise(polynomial: u32, sum: u32, value: u64, count: u32) -> u32 {
        let mut sum = sum;
        for byte in value.to_le_bytes().iter().take(count as usize) {
            sum ^= u32::from(*byte);
            for _ in 0..8 {
                sum = (sum >> 1) ^ (polynomial & 0u32.wrapping_sub(sum & 1));
            }
        }
        sum
    }

    fn check(polynomial: u32) -> u32 {
        !b"123456789".iter().fold(!0, |sum, &b| crc(polynomial, sum, u64::from(b), 1))
    }

    /// The catalogue's check values for the string "123456789".
    #[test]
    fn matches_the_published_check_values() {
        assert_eq!(check(IEEE), 0xcbf4_3926);
        assert_eq!(check(CASTAGNOLI), 0xe306_9283);
    }

    #[test]
    fn matches_the_definition_on_every_width() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            for polynomial in [IEEE, CASTAGNOLI] {
                for count in [1, 2, 4, 8] {
                    assert_eq!(
                        crc(polynomial, x as u32, x.rotate_left(29), count),
                        bitwise(polynomial, x as u32, x.rotate_left(29), count)
                    );
                }
            }
        }
    }

    /// Host time of the table against the definition: `cargo test --release -p simee-emu-a64interp
    /// -- --ignored --nocapture crc_speed`.
    #[test]
    #[ignore = "a measurement"]
    fn crc_speed() {
        use std::hint::black_box;
        use std::time::Instant;
        let n = 20_000_000u64;
        for (name, f) in [("bitwise", bitwise as fn(u32, u32, u64, u32) -> u32), ("table", crc)] {
            let start = Instant::now();
            let mut sum = 0;
            for i in 0..n {
                sum = f(black_box(CASTAGNOLI), sum, black_box(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)), 8);
            }
            black_box(sum);
            std::println!("{name}: {:.1} ns per CRC32CX", start.elapsed().as_nanos() as f64 / n as f64);
        }
    }
}
