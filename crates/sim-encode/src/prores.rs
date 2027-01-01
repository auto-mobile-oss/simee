//! Apple ProRes 4444 (SMPTE RDD 36) for a take's master file: 16-bit RGBA pictures in, one coded
//! frame per picture out, in pure Rust so every host writes it. Intra only, progressive, 4:4:4,
//! no alpha plane, a flat quantization matrix and one quantizer for the frame.
//!
//! A picture is Y'CbCr 4:4:4 (BT.709, limited range, 12 bits) cut into 16x16 macroblocks, and
//! the macroblocks of one row into slices of up to 8. A slice codes each plane as its blocks'
//! DC coefficients (the first absolute, the rest as sign-aware differences) and then every AC
//! coefficient in scan order across all of its blocks, as run/level pairs in adaptive
//! Rice/exp-Golomb codes.

use crate::{Error, Result};

/// How finely a frame is quantized: the step of a coefficient is the matrix's 4 times this, in
/// 12-bit steps. 4444 takes 2 (half an 8-bit level); 4444 XQ keeps more of the picture at 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality(pub u8);

impl Quality {
    pub const P4444: Quality = Quality(2);
    pub const XQ: Quality = Quality(1);
}

/// Macroblocks across a slice, at most (a power of two, so blocks per slice stay one).
const SLICE_MBS: usize = 8;
const LOG2_SLICE_MBS: u8 = 3;
/// The flat quantization matrix value both planes' header leaves to the decoder's default.
const QMAT: i32 = 4;

/// The order the 64 coefficients of a block are coded in, as raster positions.
const SCAN: [usize; 64] = [
    0, 1, 8, 9, 2, 3, 10, 11, 16, 17, 24, 25, 18, 19, 26, 27, 4, 5, 12, 20, 13, 6, 7, 14, 21, 28, 29, 22, 15, 23, 30, 31, 32, 33, 40, 48,
    41, 34, 35, 42, 49, 56, 57, 50, 43, 36, 37, 44, 51, 58, 59, 52, 45, 38, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The codebook that codes the next run of zeros, by the run before it (capped at 15).
const RUN_CB: [u8; 16] = [0x06, 0x06, 0x05, 0x05, 0x04, 0x29, 0x29, 0x29, 0x29, 0x28, 0x28, 0x28, 0x28, 0x28, 0x28, 0x4C];
/// The codebook that codes the next level, by the level before it (capped at 9).
const LEVEL_CB: [u8; 10] = [0x04, 0x0A, 0x05, 0x06, 0x04, 0x28, 0x28, 0x28, 0x28, 0x4C];
/// The codebook that codes a DC difference, by the code before it (capped at 6).
const DC_CB: [u8; 7] = [0x04, 0x28, 0x28, 0x4D, 0x4D, 0x70, 0x70];
/// The codebook of a slice's first DC.
const FIRST_DC_CB: u8 = 0xB8;

/// Bits, most significant first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, n: u32, value: u32) {
        debug_assert!(n <= 32 && (n == 32 || value < 1 << n));
        self.acc = (self.acc << n) | u64::from(value);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.bytes.push((self.acc >> self.n) as u8);
        }
    }

    /// `n` zeros (n may exceed 32).
    fn zeros(&mut self, mut n: u32) {
        while n > 0 {
            let k = n.min(24);
            self.put(k, 0);
            n -= k;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(pad, 0);
        }
        self.bytes
    }
}

/// One value in the adaptive code a `codebook` byte names: its Rice order in the top 3 bits, its
/// exp-Golomb order in the next 3 and, in the low 2, one less than the prefix length (zeros before the
/// first 1) at which the Rice code turns into the exp-Golomb one.
fn put_codeword(out: &mut Bits, codebook: u8, value: u32) {
    let switch_bits = u32::from(codebook & 3) + 1;
    let rice = u32::from(codebook >> 5);
    let exp_order = u32::from((codebook >> 2) & 7);
    let first_exp = switch_bits << rice;
    if value >= first_exp {
        let v = value - first_exp + (1 << exp_order);
        let exp = 31 - v.leading_zeros();
        out.zeros(exp - exp_order + switch_bits);
        out.put(exp + 1, v);
    } else if rice > 0 {
        out.zeros(value >> rice);
        out.put(1, 1);
        out.put(rice, value & ((1 << rice) - 1));
    } else {
        out.zeros(value);
        out.put(1, 1);
    }
}

/// A signed number as the unsigned one the codes carry: 0, -1, 1, -2 ... for 0, 1, 2, 3 ...
fn fold(x: i32) -> u32 {
    ((x << 1) ^ (x >> 31)) as u32
}

/// A block's quantized coefficients, DC first, as raster positions.
type Block = [i32; 64];

/// A plane's blocks of one slice, coded: the DCs, then the ACs across all blocks.
fn code_plane(blocks: &[Block]) -> Vec<u8> {
    let mut out = Bits::default();
    put_codeword(&mut out, FIRST_DC_CB, fold(blocks[0][0]));
    let (mut prev, mut sign, mut before) = (blocks[0][0], 0i32, 5usize);
    for b in &blocks[1..] {
        let delta = b[0] - prev;
        let m = delta.unsigned_abs();
        let want = if delta < 0 { -1 } else { 0 };
        // The decoder flips its running sign on an odd code, keeps it on an even one and clears it on 0.
        let code = if m == 0 {
            sign = 0;
            0
        } else if want != sign {
            sign = want;
            2 * m - 1
        } else {
            2 * m
        };
        put_codeword(&mut out, DC_CB[before.min(6)], code);
        before = code as usize;
        prev = b[0];
    }
    let count = blocks.len();
    let (mut run, mut level) = (4usize, 2usize);
    let mut last = count - 1;
    for i in 1..64 {
        for (k, b) in blocks.iter().enumerate() {
            let v = b[SCAN[i]];
            if v == 0 {
                continue;
            }
            let pos = i * count + k;
            let gap = pos - last - 1;
            put_codeword(&mut out, RUN_CB[run.min(15)], gap as u32);
            put_codeword(&mut out, LEVEL_CB[level.min(9)], v.unsigned_abs() - 1);
            out.put(1, u32::from(v < 0));
            run = gap;
            level = v.unsigned_abs() as usize;
            last = pos;
        }
    }
    out.finish()
}

/// The 8x8 orthonormal DCT of `px` (centered samples), in raster order.
fn dct(px: &[f32; 64], cos: &[[f32; 8]; 8]) -> [f32; 64] {
    let mut tmp = [0f32; 64];
    for y in 0..8 {
        for u in 0..8 {
            let mut s = 0.0;
            for x in 0..8 {
                s += px[y * 8 + x] * cos[u][x];
            }
            tmp[y * 8 + u] = s;
        }
    }
    let mut out = [0f32; 64];
    for u in 0..8 {
        for v in 0..8 {
            let mut s = 0.0;
            for y in 0..8 {
                s += tmp[y * 8 + u] * cos[v][y];
            }
            out[v * 8 + u] = s;
        }
    }
    out
}

fn cos_table() -> [[f32; 8]; 8] {
    let mut t = [[0f32; 8]; 8];
    for (u, row) in t.iter_mut().enumerate() {
        let c = if u == 0 { (1.0f64 / 8.0).sqrt() } else { 0.5 };
        for (x, v) in row.iter_mut().enumerate() {
            *v = (c * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos()) as f32;
        }
    }
    t
}

/// A picture's three planes at 12 bits, padded to whole macroblocks by repeating the edge.
struct Planes {
    stride: usize,
    y: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
}

/// BT.709 limited range at 12 bits from 16-bit R'G'B'.
fn planes(rgba: &[u16], (w, h): (usize, usize), (pw, ph): (usize, usize)) -> Planes {
    let mut p = Planes { stride: pw, y: vec![0; pw * ph], cb: vec![0; pw * ph], cr: vec![0; pw * ph] };
    for row in 0..ph {
        let src = row.min(h - 1) * w;
        for col in 0..pw {
            let i = (src + col.min(w - 1)) * 4;
            let (r, g, b) = (f32::from(rgba[i]) / 65535.0, f32::from(rgba[i + 1]) / 65535.0, f32::from(rgba[i + 2]) / 65535.0);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let cb = (b - y) / 1.8556;
            let cr = (r - y) / 1.5748;
            let o = row * pw + col;
            p.y[o] = (256.0 + y * 3504.0 + 0.5) as u16;
            p.cb[o] = (2048.0 + cb * 3584.0 + 0.5).clamp(256.0, 3840.0) as u16;
            p.cr[o] = (2048.0 + cr * 3584.0 + 0.5).clamp(256.0, 3840.0) as u16;
        }
    }
    p
}

/// The four blocks of the macroblock at `mb_x`, `mb_y` in `plane`, quantized, in coded order:
/// luma goes top left, top right, bottom left, bottom right; chroma goes down each column first
/// (top left, bottom left, top right, bottom right).
fn macroblock(plane: &[u16], stride: usize, mb_x: usize, mb_y: usize, q: i32, chroma: bool, cos: &[[f32; 8]; 8]) -> [Block; 4] {
    let mut out = [[0i32; 64]; 4];
    for (n, block) in out.iter_mut().enumerate() {
        let (col, row) = if chroma { (n >> 1, n & 1) } else { (n & 1, n >> 1) };
        let (bx, by) = (mb_x * 16 + col * 8, mb_y * 16 + row * 8);
        let mut px = [0f32; 64];
        for r in 0..8 {
            for c in 0..8 {
                px[r * 8 + c] = f32::from(plane[(by + r) * stride + bx + c]) - 2048.0;
            }
        }
        let step = (QMAT * q) as f32;
        for (o, v) in block.iter_mut().zip(dct(&px, cos)) {
            *o = (v / step).round() as i32;
        }
    }
    out
}

/// The coded frame (`icpf` container) of one `width` x `height` picture of 16-bit RGBA samples.
pub fn encode_frame(rgba: &[u16], (width, height): (u32, u32), quality: Quality) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || width > 16384 || height > 16384 {
        return Err(Error::InvalidInput(format!("ProRes takes a picture of 1 to 16384 on a side, not {width}x{height}")));
    }
    if rgba.len() != w * h * 4 {
        return Err(Error::InvalidInput(format!("{} samples is not a {width}x{height} RGBA picture", rgba.len())));
    }
    if quality.0 == 0 || quality.0 > 64 {
        return Err(Error::InvalidInput(format!("a ProRes quantizer is 1 to 64, not {}", quality.0)));
    }
    let (mbw, mbh) = (w.div_ceil(16), h.div_ceil(16));
    let p = planes(rgba, (w, h), (mbw * 16, mbh * 16));
    let cos = cos_table();
    let q = i32::from(quality.0);
    let mut slices: Vec<Vec<u8>> = Vec::new();
    for mb_y in 0..mbh {
        let mut mb_x = 0;
        while mb_x < mbw {
            let mut n = SLICE_MBS;
            while n > mbw - mb_x {
                n >>= 1;
            }
            let coded: Vec<Vec<u8>> = [&p.y, &p.cb, &p.cr]
                .iter()
                .enumerate()
                .map(|(k, plane)| {
                    let blocks: Vec<Block> = (mb_x..mb_x + n).flat_map(|x| macroblock(plane, p.stride, x, mb_y, q, k > 0, &cos)).collect();
                    code_plane(&blocks)
                })
                .collect();
            let mut slice = vec![6 << 3, quality.0];
            slice.extend((coded[0].len() as u16).to_be_bytes());
            slice.extend((coded[1].len() as u16).to_be_bytes());
            for c in &coded {
                slice.extend_from_slice(c);
            }
            slices.push(slice);
            mb_x += n;
        }
    }
    let table: usize = slices.len() * 2;
    let data: usize = slices.iter().map(Vec::len).sum();
    let mut pic = vec![8 << 3];
    pic.extend(((8 + table + data) as u32).to_be_bytes());
    pic.extend((slices.len() as u16).to_be_bytes());
    pic.push(LOG2_SLICE_MBS << 4);
    for s in &slices {
        let n = u16::try_from(s.len()).map_err(|_| Error::InvalidInput("a slice outgrew 64 KB: lower the quality".into()))?;
        pic.extend(n.to_be_bytes());
    }
    for s in &slices {
        pic.extend_from_slice(s);
    }
    let mut head = Vec::with_capacity(20);
    head.extend(20u16.to_be_bytes());
    head.extend(0u16.to_be_bytes());
    head.extend(*b"simy");
    head.extend((width as u16).to_be_bytes());
    head.extend((height as u16).to_be_bytes());
    // 4:4:4, progressive; BT.709 primaries and matrix, the curve unspecified (ProRes has no code for sRGB's; the
    // movie's `colr` names it); no alpha; no matrices to load.
    head.extend([0xC0, 0, 1, 2, 1, 0, 0, 0]);
    let mut frame = Vec::with_capacity(8 + head.len() + pic.len());
    frame.extend(((8 + head.len() + pic.len()) as u32).to_be_bytes());
    frame.extend(*b"icpf");
    frame.extend(head);
    frame.extend(pic);
    Ok(frame)
}

#[cfg(test)]
mod tests;
