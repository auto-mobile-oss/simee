//! The cryptographic instructions: AES (FIPS 197), SHA-1, SHA-2 and SHA-3 (FIPS 180-4, 202), SM3
//! (GB/T 32905) and SM4 (GB/T 32907), each as its operation in Arm ARM C7.

use emu_a64dec::Op;

use crate::vector::{Operands, get, put};

/// Multiplication in AES's field, GF(2^8) modulo x^8 + x^4 + x^3 + x + 1.
const fn field_mul(a: u8, b: u8) -> u8 {
    let (mut a, mut b, mut out) = (a, b, 0);
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        a = (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    out
}

/// AES's S-box: the field inverse, then the affine map.
const AES_SBOX: [u8; 256] = {
    let mut table = [0; 256];
    let mut x = 0;
    while x < 256 {
        // x^254 is x's inverse, and 0 for 0.
        let mut inverse = 1;
        let mut i = 0;
        while i < 254 {
            inverse = field_mul(inverse, x as u8);
            i += 1;
        }
        let v = inverse;
        table[x] = v ^ v.rotate_left(1) ^ v.rotate_left(2) ^ v.rotate_left(3) ^ v.rotate_left(4) ^ 0x63;
        x += 1;
    }
    table
};

const AES_INVERSE_SBOX: [u8; 256] = {
    let mut table = [0; 256];
    let mut x = 0;
    while x < 256 {
        table[AES_SBOX[x] as usize] = x as u8;
        x += 1;
    }
    table
};

/// SM4's S-box, from the standard.
#[rustfmt::skip]
const SM4_SBOX: [u8; 256] = [
    0xd6, 0x90, 0xe9, 0xfe, 0xcc, 0xe1, 0x3d, 0xb7, 0x16, 0xb6, 0x14, 0xc2, 0x28, 0xfb, 0x2c, 0x05,
    0x2b, 0x67, 0x9a, 0x76, 0x2a, 0xbe, 0x04, 0xc3, 0xaa, 0x44, 0x13, 0x26, 0x49, 0x86, 0x06, 0x99,
    0x9c, 0x42, 0x50, 0xf4, 0x91, 0xef, 0x98, 0x7a, 0x33, 0x54, 0x0b, 0x43, 0xed, 0xcf, 0xac, 0x62,
    0xe4, 0xb3, 0x1c, 0xa9, 0xc9, 0x08, 0xe8, 0x95, 0x80, 0xdf, 0x94, 0xfa, 0x75, 0x8f, 0x3f, 0xa6,
    0x47, 0x07, 0xa7, 0xfc, 0xf3, 0x73, 0x17, 0xba, 0x83, 0x59, 0x3c, 0x19, 0xe6, 0x85, 0x4f, 0xa8,
    0x68, 0x6b, 0x81, 0xb2, 0x71, 0x64, 0xda, 0x8b, 0xf8, 0xeb, 0x0f, 0x4b, 0x70, 0x56, 0x9d, 0x35,
    0x1e, 0x24, 0x0e, 0x5e, 0x63, 0x58, 0xd1, 0xa2, 0x25, 0x22, 0x7c, 0x3b, 0x01, 0x21, 0x78, 0x87,
    0xd4, 0x00, 0x46, 0x57, 0x9f, 0xd3, 0x27, 0x52, 0x4c, 0x36, 0x02, 0xe7, 0xa0, 0xc4, 0xc8, 0x9e,
    0xea, 0xbf, 0x8a, 0xd2, 0x40, 0xc7, 0x38, 0xb5, 0xa3, 0xf7, 0xf2, 0xce, 0xf9, 0x61, 0x15, 0xa1,
    0xe0, 0xae, 0x5d, 0xa4, 0x9b, 0x34, 0x1a, 0x55, 0xad, 0x93, 0x32, 0x30, 0xf5, 0x8c, 0xb1, 0xe3,
    0x1d, 0xf6, 0xe2, 0x2e, 0x82, 0x66, 0xca, 0x60, 0xc0, 0x29, 0x23, 0xab, 0x0d, 0x53, 0x4e, 0x6f,
    0xd5, 0xdb, 0x37, 0x45, 0xde, 0xfd, 0x8e, 0x2f, 0x03, 0xff, 0x6a, 0x72, 0x6d, 0x6c, 0x5b, 0x51,
    0x8d, 0x1b, 0xaf, 0x92, 0xbb, 0xdd, 0xbc, 0x7f, 0x11, 0xd9, 0x5c, 0x41, 0x1f, 0x10, 0x5a, 0xd8,
    0x0a, 0xc1, 0x31, 0x88, 0xa5, 0xcd, 0x7b, 0xbd, 0x2d, 0x74, 0xd0, 0x12, 0xb8, 0xe5, 0xb4, 0xb0,
    0x89, 0x69, 0x97, 0x4a, 0x0c, 0x96, 0x77, 0x7e, 0x65, 0xb9, 0xf1, 0x09, 0xc5, 0x6e, 0xc6, 0x84,
    0x18, 0xf0, 0x7d, 0xec, 0x3a, 0xdc, 0x4d, 0x20, 0x79, 0xee, 0x5f, 0x3e, 0xd7, 0xcb, 0x39, 0x48,
];

fn substitute(state: [u8; 16], table: &[u8; 256]) -> [u8; 16] {
    state.map(|b| table[usize::from(b)])
}

/// `ShiftRows` with `step` 5, its inverse with 13: byte `i` comes from byte `i * step`.
fn shift_rows(state: [u8; 16], step: usize) -> [u8; 16] {
    core::array::from_fn(|i| {
        let (column, row) = (i / 4, i % 4);
        let from = if step == 5 { (column + row) % 4 } else { (column + 4 - row) % 4 };
        state[4 * from + row]
    })
}

/// Each multiplier `MixColumns` and its inverse use, times every byte.
const fn product_table(by: u8) -> [u8; 256] {
    let mut table = [0; 256];
    let mut x = 0;
    while x < 256 {
        table[x] = field_mul(x as u8, by);
        x += 1;
    }
    table
}

static TIMES_1: [u8; 256] = product_table(1);
static TIMES_2: [u8; 256] = product_table(2);
static TIMES_3: [u8; 256] = product_table(3);
static TIMES_9: [u8; 256] = product_table(9);
static TIMES_11: [u8; 256] = product_table(11);
static TIMES_13: [u8; 256] = product_table(13);
static TIMES_14: [u8; 256] = product_table(14);

fn times_table(by: u8) -> &'static [u8; 256] {
    match by {
        1 => &TIMES_1,
        2 => &TIMES_2,
        3 => &TIMES_3,
        9 => &TIMES_9,
        11 => &TIMES_11,
        13 => &TIMES_13,
        _ => &TIMES_14,
    }
}

/// `MixColumns` and its inverse: each column times a circulant matrix.
fn mix_columns(state: [u8; 16], matrix: [u8; 4]) -> [u8; 16] {
    let tables = matrix.map(times_table);
    let mut out = [0; 16];
    for (column, bytes) in state.as_chunks::<4>().0.iter().enumerate() {
        for row in 0..4 {
            out[4 * column + row] = (0..4).fold(0, |sum, k| sum ^ tables[(k + 4 - row) % 4][usize::from(bytes[k])]);
        }
    }
    out
}

fn words(value: u128) -> [u32; 4] {
    core::array::from_fn(|i| (value >> (32 * i)) as u32)
}

fn from_words(w: [u32; 4]) -> u128 {
    w.iter().rev().fold(0, |out, &w| out << 32 | u128::from(w))
}

fn choose(x: u32, y: u32, z: u32) -> u32 {
    ((y ^ z) & x) ^ z
}

fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | ((x | y) & z)
}

/// Four rounds of SHA-1: `hash` is A to D, `e` is E, `work` the message words and constant.
fn sha1(op: Op, hash: u128, e: u32, work: u128) -> u128 {
    let mut x = words(hash);
    let mut e = e;
    for w in words(work) {
        let t = match op {
            Op::Sha1c => choose(x[1], x[2], x[3]),
            Op::Sha1m => majority(x[1], x[2], x[3]),
            _ => x[1] ^ x[2] ^ x[3],
        };
        e = e.wrapping_add(x[0].rotate_left(5)).wrapping_add(t).wrapping_add(w);
        x[1] = x[1].rotate_left(30);
        (x, e) = ([e, x[0], x[1], x[2]], x[3]);
    }
    from_words(x)
}

/// Four rounds of SHA-256: the two halves of the state after them.
fn sha256(abcd: u128, efgh: u128, work: u128) -> (u128, u128) {
    let (mut x, mut y) = (words(abcd), words(efgh));
    for w in words(work) {
        let sigma1 = y[0].rotate_right(6) ^ y[0].rotate_right(11) ^ y[0].rotate_right(25);
        let sigma0 = x[0].rotate_right(2) ^ x[0].rotate_right(13) ^ x[0].rotate_right(22);
        let t = y[3].wrapping_add(sigma1).wrapping_add(choose(y[0], y[1], y[2])).wrapping_add(w);
        let low = t.wrapping_add(x[3]);
        let high = t.wrapping_add(sigma0).wrapping_add(majority(x[0], x[1], x[2]));
        (x, y) = ([high, x[0], x[1], x[2]], [low, y[0], y[1], y[2]]);
    }
    (from_words(x), from_words(y))
}

fn halves(value: u128) -> (u64, u64) {
    (value as u64, (value >> 64) as u64)
}

fn join(low: u64, high: u64) -> u128 {
    u128::from(high) << 64 | u128::from(low)
}

fn sha512(op: Op, d: u128, n: u128, m: u128) -> u128 {
    let ((dl, dh), (nl, nh), (ml, mh)) = (halves(d), halves(n), halves(m));
    let big1 = |x: u64| x.rotate_right(14) ^ x.rotate_right(18) ^ x.rotate_right(41);
    let big0 = |x: u64| x.rotate_right(28) ^ x.rotate_right(34) ^ x.rotate_right(39);
    let small0 = |x: u64| x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7);
    let small1 = |x: u64| x.rotate_right(19) ^ x.rotate_right(61) ^ (x >> 6);
    let choose = |x: u64, y: u64, z: u64| (x & y) ^ (!x & z);
    let majority = |x: u64, y: u64, z: u64| (x & y) ^ (x & z) ^ (y & z);
    match op {
        Op::Sha512h => {
            let high = choose(mh, nl, nh).wrapping_add(big1(mh)).wrapping_add(dh);
            let t = high.wrapping_add(ml);
            let low = choose(t, mh, nl).wrapping_add(big1(t)).wrapping_add(dl);
            join(low, high)
        }
        Op::Sha512h2 => {
            let high = majority(nl, mh, ml).wrapping_add(big0(ml)).wrapping_add(dh);
            let low = majority(high, ml, mh).wrapping_add(big0(high)).wrapping_add(dl);
            join(low, high)
        }
        Op::Sha512su0 => join(dl.wrapping_add(small0(dh)), dh.wrapping_add(small0(nl))),
        _ => join(dl.wrapping_add(small1(nl)).wrapping_add(ml), dh.wrapping_add(small1(nh)).wrapping_add(mh)),
    }
}

/// SM3's permutation P0.
fn p0(x: u32) -> u32 {
    x ^ x.rotate_left(9) ^ x.rotate_left(17)
}

/// SM3's permutation P1.
fn p1(x: u32) -> u32 {
    x ^ x.rotate_left(15) ^ x.rotate_left(23)
}

/// One round of SM3's compression, on half the state; `word` is `Wj` or `W'j`.
fn sm3_round(op: Op, d: u128, n: u128, word: u32) -> u128 {
    let [d0, d1, d2, d3] = words(d);
    let top = words(n)[3];
    let parity = d3 ^ d2 ^ d1;
    match op {
        Op::Sm3tt1a | Op::Sm3tt1b => {
            let f = if op == Op::Sm3tt1a { parity } else { majority(d3, d2, d1) };
            let t = f.wrapping_add(d0).wrapping_add(top ^ d3.rotate_left(12)).wrapping_add(word);
            from_words([d1, d2.rotate_left(9), d3, t])
        }
        _ => {
            let g = if op == Op::Sm3tt2a { parity } else { choose(d3, d2, d1) };
            let t = g.wrapping_add(d0).wrapping_add(top).wrapping_add(word);
            from_words([d1, d2.rotate_left(19), d3, p0(t)])
        }
    }
}

/// Four rounds of SM4, or of its key schedule, which differ in the linear map.
fn sm4(state: u128, keys: u128, schedule: bool) -> u128 {
    let mut x = words(state);
    for key in words(keys) {
        let t = x[1] ^ x[2] ^ x[3] ^ key;
        let t = u32::from_le_bytes(t.to_le_bytes().map(|b| SM4_SBOX[usize::from(b)]));
        let t = if schedule {
            t ^ t.rotate_left(13) ^ t.rotate_left(23)
        } else {
            t ^ t.rotate_left(2) ^ t.rotate_left(10) ^ t.rotate_left(18) ^ t.rotate_left(24)
        };
        x = [x[1], x[2], x[3], x[0] ^ t];
    }
    from_words(x)
}

/// The instruction's result, or `None` when it isn't one of these.
pub(crate) fn execute(op: Op, o: &Operands, imm: Option<u64>) -> Option<u128> {
    use Op::*;
    let (d, n, m, a) = (o.d, o.n, o.m, o.a);
    let low = |v: u128| v as u32;
    Some(match op {
        Aese => u128::from_le_bytes(substitute(shift_rows((d ^ n).to_le_bytes(), 5), &AES_SBOX)),
        Aesd => u128::from_le_bytes(substitute(shift_rows((d ^ n).to_le_bytes(), 13), &AES_INVERSE_SBOX)),
        Aesmc => u128::from_le_bytes(mix_columns(n.to_le_bytes(), [2, 3, 1, 1])),
        Aesimc => u128::from_le_bytes(mix_columns(n.to_le_bytes(), [14, 11, 13, 9])),
        Sha1c | Sha1p | Sha1m => sha1(op, d, low(n), m),
        Sha1h => u128::from(low(n).rotate_left(30)),
        Sha1su0 => ((d >> 64) | (n << 64)) ^ d ^ m,
        Sha1su1 => {
            let mut t = words(d ^ (n >> 32)).map(|w| w.rotate_left(1));
            t[3] ^= t[0].rotate_left(1);
            from_words(t)
        }
        Sha256h => sha256(d, n, m).0,
        Sha256h2 => sha256(n, d, m).1,
        Sha256su0 => {
            let (x, next) = (words(d), words((d >> 32) | (n << 96)));
            from_words(core::array::from_fn(|i| {
                let w = next[i];
                x[i].wrapping_add(w.rotate_right(7) ^ w.rotate_right(18) ^ (w >> 3))
            }))
        }
        Sha256su1 => {
            let (x, t0, third) = (words(d), words((n >> 32) | (m << 96)), words(m));
            let sigma = |w: u32| w.rotate_right(17) ^ w.rotate_right(19) ^ (w >> 10);
            let mut out = [0; 4];
            for i in 0..4 {
                let t1 = if i < 2 { third[2 + i] } else { out[i - 2] };
                out[i] = sigma(t1).wrapping_add(x[i]).wrapping_add(t0[i]);
            }
            from_words(out)
        }
        Sha512h | Sha512h2 | Sha512su0 | Sha512su1 => sha512(op, d, n, m),
        Eor3 => n ^ m ^ a,
        Bcax => n ^ (m & !a),
        Rax1 => {
            let mut out = 0;
            for i in 0..2 {
                put(&mut out, i, 64, get(n, i, 64) ^ get(m, i, 64).rotate_left(1));
            }
            out
        }
        Xar => {
            let by = imm.unwrap_or(0) as u32;
            let mut out = 0;
            for i in 0..2 {
                put(&mut out, i, 64, (get(n, i, 64) ^ get(m, i, 64)).rotate_right(by));
            }
            out
        }
        Sm3ss1 => {
            let t = words(n)[3].rotate_left(12).wrapping_add(words(m)[3]).wrapping_add(words(a)[3]);
            from_words([0, 0, 0, t.rotate_left(7)])
        }
        Sm3tt1a | Sm3tt1b | Sm3tt2a | Sm3tt2b => sm3_round(op, d, n, words(m)[(imm.unwrap_or(0) & 3) as usize]),
        Sm3partw1 => {
            let (x, third) = (words(d ^ n), words(m));
            let mut out = [0; 4];
            for i in 0..3 {
                out[i] = p1(x[i] ^ third[i + 1].rotate_left(15));
            }
            out[3] = p1(x[3] ^ out[0].rotate_left(15));
            from_words(out)
        }
        Sm3partw2 => {
            let (x, second, third) = (words(d), words(n), words(m));
            let t: [u32; 4] = core::array::from_fn(|i| second[i] ^ third[i].rotate_left(7));
            let mut out: [u32; 4] = core::array::from_fn(|i| x[i] ^ t[i]);
            out[3] ^= p1(t[0].rotate_left(15));
            from_words(out)
        }
        Sm4e => sm4(d, n, false),
        Sm4ekey => sm4(n, m, true),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use emu_a64dec::Op;

    use super::{Operands, execute, field_mul, from_words, mix_columns, words};

    /// The tables give what the field's definition does, for both matrices and every byte.
    #[test]
    fn mix_columns_matches_the_field_definition() {
        for matrix in [[2, 3, 1, 1], [14, 11, 13, 9]] {
            for seed in 0..256u32 {
                let state: [u8; 16] =
                    core::array::from_fn(|i| (seed.wrapping_mul(31).wrapping_add(i as u32 * 17) ^ (i as u32 * seed)) as u8);
                let expect: [u8; 16] = core::array::from_fn(|i| {
                    let (column, row) = (i / 4, i % 4);
                    (0..4).fold(0, |out, k| out ^ field_mul(state[4 * column + k], matrix[(k + 4 - row) % 4]))
                });
                assert_eq!(mix_columns(state, matrix), expect);
            }
        }
    }

    /// FIPS 197 appendix B's first round: SubBytes, ShiftRows and MixColumns of the example.
    #[test]
    fn aes_round_matches_fips_197() {
        let state = u128::from_le_bytes([0x19, 0x3d, 0xe3, 0xbe, 0xa0, 0xf4, 0xe2, 0x2b, 0x9a, 0xc6, 0x8d, 0x2a, 0xe9, 0xf8, 0x48, 0x08]);
        let after = run(super::Op::Aese, state, 0, 0, 0, None);
        let mixed = run(super::Op::Aesmc, 0, after, 0, 0, None);
        assert_eq!(mixed.to_le_bytes(), [0x04, 0x66, 0x81, 0xe5, 0xe0, 0xcb, 0x19, 0x9a, 0x48, 0xf8, 0xd3, 0x7a, 0x28, 0x06, 0x26, 0x4c]);
    }

    fn run(op: Op, d: u128, n: u128, m: u128, a: u128, imm: Option<u64>) -> u128 {
        let o = Operands { bits: 32, q: true, scalar: false, d, n, m, a };
        execute(op, &o, imm).unwrap_or_default()
    }

    /// The host these tests are compared on has no SM4: GB/T 32907's examples instead. The second,
    /// a million encryptions, reads every entry of the S-box.
    #[test]
    fn sm4_encrypts_the_standards_examples() {
        let block = |w: [u32; 4]| from_words(w);
        let key = [0x0123_4567, 0x89ab_cdef, 0xfedc_ba98, 0x7654_3210];
        let system = [0xa3b1_bac6, 0x56aa_3350, 0x677d_9197, 0xb270_22dc];
        let mut k = block(core::array::from_fn(|i| key[i] ^ system[i]));
        let mut round_keys = [0; 8];
        for (i, keys) in round_keys.iter_mut().enumerate() {
            let constant =
                block(core::array::from_fn(|j| u32::from_be_bytes(core::array::from_fn(|b| (((4 * (4 * i + j) + b) * 7) % 256) as u8))));
            k = run(Op::Sm4ekey, 0, k, constant, 0, None);
            *keys = k;
        }
        let encrypt = |plain: u128| {
            let state = round_keys.iter().fold(plain, |state, &keys| run(Op::Sm4e, state, keys, 0, 0, None));
            let w = words(state);
            block([w[3], w[2], w[1], w[0]])
        };
        let once = encrypt(block(key));
        assert_eq!(words(once), [0x681e_df34, 0xd206_965e, 0x86b3_e94f, 0x536e_4246]);
        let mut many = once;
        for _ in 1..1_000_000 {
            many = encrypt(many);
        }
        assert_eq!(words(many), [0x5952_98c7, 0xc6fd_271f, 0x0402_f804, 0xc33d_3f66]);
    }

    /// The host has no SM3 either: GB/T 32905's hash of "abc", with the instructions in the order
    /// the Arm ARM intends them.
    #[test]
    fn sm3_hashes_the_standards_example() {
        let mut w = [0u32; 68];
        w[0] = 0x6162_6380;
        w[15] = 24;
        // W16 to W67, four at a time.
        for j in (16..68).step_by(4) {
            let at = |from: usize| from_words(core::array::from_fn(|i| w[from + i]));
            let d = at(j - 16);
            let n = at(j - 9);
            // PARTW1 reads W[j-3..j] from the upper three words of its last operand.
            let first = run(Op::Sm3partw1, d, n, at(j - 4), 0, None);
            let second_n = from_words(core::array::from_fn(|i| w[j - 6 + i]));
            let second_m = at(j - 13);
            let out = words(run(Op::Sm3partw2, first, second_n, second_m, 0, None));
            w[j..j + 4].copy_from_slice(&out);
        }
        let start: [u32; 8] = [0x7380_166f, 0x4914_b2b9, 0x1724_42d7, 0xda8a_0600, 0xa96f_30bc, 0x1631_38aa, 0xe38d_ee4d, 0xb0fb_0e4e];
        // The registers hold A in the top word.
        let mut abcd = from_words([start[3], start[2], start[1], start[0]]);
        let mut efgh = from_words([start[7], start[6], start[5], start[4]]);
        for j in 0..64 {
            let constant: u32 = if j < 16 { 0x79cc_4519 } else { 0x7a87_9d8a };
            let t = from_words([0, 0, 0, constant.rotate_left(j as u32 % 32)]);
            let ss1 = run(Op::Sm3ss1, 0, abcd, efgh, t, None);
            let plain = from_words(core::array::from_fn(|i| w[j - j % 4 + i]));
            let mixed = from_words(core::array::from_fn(|i| w[j - j % 4 + i] ^ w[j - j % 4 + i + 4]));
            let lane = Some(j as u64 % 4);
            let (first, second) = if j < 16 { (Op::Sm3tt1a, Op::Sm3tt2a) } else { (Op::Sm3tt1b, Op::Sm3tt2b) };
            abcd = run(first, abcd, ss1, mixed, 0, lane);
            efgh = run(second, efgh, ss1, plain, 0, lane);
        }
        let (a, e) = (words(abcd), words(efgh));
        let hash: [u32; 8] = core::array::from_fn(|i| start[i] ^ if i < 4 { a[3 - i] } else { e[7 - i] });
        assert_eq!(hash, [0x66c7_f0f4, 0x62ee_edd9, 0xd1f2_d46b, 0xdc10_e4e2, 0x4167_c487, 0x5cf2_f7a2, 0x297d_a02b, 0x8f4b_a8e0]);
    }

    /// Host time of `AESMC` by tables against the field's definition: `cargo test --release -p
    /// simee-emu-a64interp -- --ignored --nocapture aesmc_speed`.
    #[test]
    #[ignore = "a measurement"]
    fn aesmc_speed() {
        use std::hint::black_box;
        use std::time::Instant;
        let n = 5_000_000u64;
        let slow = |state: [u8; 16]| -> [u8; 16] {
            core::array::from_fn(|i| {
                let (column, row) = (i / 4, i % 4);
                (0..4).fold(0, |out, k| out ^ field_mul(state[4 * column + k], [2, 3, 1, 1][(k + 4 - row) % 4]))
            })
        };
        for (name, f) in [("definition", &slow as &dyn Fn([u8; 16]) -> [u8; 16]), ("table", &|s| mix_columns(s, [2, 3, 1, 1]))] {
            let start = Instant::now();
            let mut state = [7u8; 16];
            for _ in 0..n {
                state = f(black_box(state));
            }
            black_box(state);
            std::println!("{name}: {:.1} ns per AESMC", start.elapsed().as_nanos() as f64 / n as f64);
        }
    }
}
