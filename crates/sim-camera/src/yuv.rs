//! Planar 4:2:0 pictures (NV12 and I420) and their conversion to BGRA, in either matrix and range.
//!
//! A source whose camera or decoder delivers 4:2:0 hands the hub a [`Yuv420`] instead of BGRA
//! ([`crate::frame::Pixels::Yuv`]): fitting it to another size scales its planes, and a consumer
//! converts only when it asks for BGRA (once per picture, shared by every holder of the frame) or
//! repacks the planes into the layout it needs (`sim_core::yuv::from_planes`, the Android camera
//! HAL).

use std::sync::{Arc, OnceLock};

use crate::error::{Error, Result};

/// The YUV to RGB matrix of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    /// The matrix a player assumes for a stream that doesn't say: BT.709 for HD, BT.601 below.
    pub fn for_size(width: u32, height: u32) -> Matrix {
        if width >= 1280 || height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }
}

/// The range of a picture's samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Range {
    /// Y 16..=235, chroma 16..=240: what webcams, video and the Android camera HAL use.
    Limited,
    /// Every sample 0..=255 (JPEG's, and some cameras').
    Full,
}

/// The conversion's coefficients in 8.8 fixed point: luma gain, then the V term of red, the U and V
/// terms of green and the U term of blue; and the luma offset.
const fn coefficients(matrix: Matrix, range: Range) -> ([i32; 5], i32) {
    match (matrix, range) {
        (Matrix::Bt601, Range::Limited) => ([298, 409, 100, 208, 516], 16),
        (Matrix::Bt709, Range::Limited) => ([298, 459, 55, 136, 541], 16),
        (Matrix::Bt601, Range::Full) => ([256, 359, 88, 183, 454], 0),
        (Matrix::Bt709, Range::Full) => ([256, 403, 48, 120, 475], 0),
    }
}

/// How the chroma of a 4:2:0 picture is stored after its Y plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Chroma {
    /// One plane of U,V pairs (NV12).
    Interleaved,
    /// A U plane, then a V plane (I420, `YU12`).
    Planar,
}

impl Chroma {
    /// Bytes a `width`x`height` picture needs when its Y rows are `stride` apart and its chroma
    /// rows follow the V4L2 convention (NV12: `stride`; I420: `stride / 2`). The last chroma row
    /// may omit its padding.
    pub(crate) fn size(self, width: usize, height: usize, stride: usize) -> usize {
        let rows = height.div_ceil(2);
        match self {
            Chroma::Interleaved => stride * height + stride * rows.saturating_sub(1) + width.div_ceil(2) * 2,
            Chroma::Planar => {
                // The V plane starts after the whole U plane.
                let c = stride / 2;
                stride * height + c * rows + c * rows.saturating_sub(1) + width.div_ceil(2)
            }
        }
    }
}

/// Where a picture's planes are in memory: the Y plane's rows `y_stride` apart; the chroma at
/// `c` (rows `c_stride` apart), and for [`Chroma::Planar`] the V plane `v_at` bytes into `c`.
struct Layout<'a> {
    y: &'a [u8],
    y_stride: usize,
    c: &'a [u8],
    c_stride: usize,
    chroma: Chroma,
    v_at: usize,
}

/// NV12 or I420 to opaque BGRA, each chroma sample shared by its 2x2 pixels. The planes follow one
/// another in `src`, the Y plane's rows `stride` bytes apart (chroma rows as [`Chroma::size`]
/// says). `None` when `src` is shorter than that, or the size is empty.
#[cfg(any(target_os = "linux", windows, test))]
pub(crate) fn planar_to_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    chroma: Chroma,
    matrix: Matrix,
    range: Range,
) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || stride < w || (chroma == Chroma::Planar && !stride.is_multiple_of(2)) || src.len() < chroma.size(w, h, stride) {
        return None;
    }
    let c_stride = if chroma == Chroma::Interleaved { stride } else { stride / 2 };
    let (y, c) = src.split_at(stride * h);
    let layout = Layout { y, y_stride: stride, c, c_stride, chroma, v_at: c_stride * h.div_ceil(2) };
    Some(convert(&layout, w, h, matrix, range))
}

/// Converts planes the caller has checked are long enough for `w`x`h`.
fn convert(p: &Layout<'_>, w: usize, h: usize, matrix: Matrix, range: Range) -> Vec<u8> {
    let (k, offset) = coefficients(matrix, range);
    let cw = w.div_ceil(2);
    let mut out = vec![0u8; w * h * 4];
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let y_row = &p.y[y * p.y_stride..][..w];
        let at = (y / 2) * p.c_stride;
        // This row's chroma, a (U, V) pair for each pair of pixels.
        match p.chroma {
            Chroma::Interleaved => {
                let line = &p.c[at..][..cw * 2];
                paint(row, y_row, line.as_chunks::<2>().0.iter().map(|q| (q[0], q[1])), k, offset);
            }
            Chroma::Planar => {
                let (u_row, v_row) = (&p.c[at..][..cw], &p.c[p.v_at + at..][..cw]);
                paint(row, y_row, u_row.iter().copied().zip(v_row.iter().copied()), k, offset);
            }
        }
    }
    out
}

/// One row of pixels from its luma and the (U, V) of each pair of them: the chroma terms are worked
/// out once per pair, and an odd last pixel has a pair of its own.
fn paint(row: &mut [u8], luma: &[u8], mut chroma: impl Iterator<Item = (u8, u8)>, k: [i32; 5], offset: i32) {
    let (pairs, tail) = row.as_chunks_mut::<8>();
    let (lumas, odd) = luma.as_chunks::<2>();
    for ((px, l), (u, v)) in pairs.iter_mut().zip(lumas).zip(&mut chroma) {
        let [blue, green, red] = chroma_terms(u, v, k);
        px[..4].copy_from_slice(&pixel(l[0], blue, green, red, k[0], offset));
        px[4..].copy_from_slice(&pixel(l[1], blue, green, red, k[0], offset));
    }
    if let (Some(&l), Some((u, v))) = (odd.first(), chroma.next()) {
        let [blue, green, red] = chroma_terms(u, v, k);
        tail[..4].copy_from_slice(&pixel(l, blue, green, red, k[0], offset));
    }
}

/// What a (U, V) adds to a pixel's blue, green and red, in 8.8 fixed point with the rounding.
#[inline(always)]
fn chroma_terms(u: u8, v: u8, [_, v_red, u_green, v_green, u_blue]: [i32; 5]) -> [i32; 3] {
    let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
    [u_blue * d + 128, 128 - u_green * d - v_green * e, v_red * e + 128]
}

#[inline(always)]
fn pixel(luma: u8, blue: i32, green: i32, red: i32, gain: i32, offset: i32) -> [u8; 4] {
    let c = gain * (i32::from(luma) - offset);
    [clamp((c + blue) >> 8), clamp((c + green) >> 8), clamp((c + red) >> 8), 0xff]
}

pub(crate) fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// One 4:2:0 picture with tightly packed planes: `width * height` bytes of Y, then the chroma at
/// half size each way (rounded up), `(width + 1) / 2` samples per row: NV12's U,V pairs, or I420's
/// U plane and then V plane. Its BGRA is made on first ask and kept, so every holder of a frame
/// shares one conversion.
#[derive(Debug)]
pub struct Yuv420 {
    width: u32,
    height: u32,
    chroma: Chroma,
    matrix: Matrix,
    range: Range,
    data: Box<[u8]>,
    bgra: OnceLock<Arc<[u8]>>,
}

impl PartialEq for Yuv420 {
    /// The same picture: size, layout, color and planes (whether it was converted yet doesn't count).
    fn eq(&self, other: &Yuv420) -> bool {
        (self.width, self.height, self.chroma, self.matrix, self.range)
            == (other.width, other.height, other.chroma, other.matrix, other.range)
            && self.data == other.data
    }
}

impl Eq for Yuv420 {}

impl Yuv420 {
    /// Bytes in a tight `width`x`height` 4:2:0 picture.
    pub const fn size(width: usize, height: usize) -> usize {
        width * height + 2 * width.div_ceil(2) * height.div_ceil(2)
    }

    /// A picture from tight planes (see [`Yuv420`]); an error when `data` isn't exactly
    /// [`Yuv420::size`] bytes or a side is 0.
    pub fn new(width: u32, height: u32, chroma: Chroma, matrix: Matrix, range: Range, data: Vec<u8>) -> Result<Yuv420> {
        let want = Self::size(width as usize, height as usize);
        if width == 0 || height == 0 || data.len() != want {
            return Err(Error::Invalid(format!("a {width}x{height} 4:2:0 picture is {want} bytes, not {}", data.len())));
        }
        Ok(Yuv420 { width, height, chroma, matrix, range, data: data.into(), bgra: OnceLock::new() })
    }

    /// A tight copy of a picture as V4L2 lays it out (Y rows `stride` apart; chroma rows `stride`
    /// apart for NV12, `stride / 2` for I420), the row padding dropped. `None` when `src` is
    /// shorter than that, a side is 0, an I420 stride is odd, or an NV12 stride can't hold a chroma
    /// row (an odd width needs `width + 1` bytes: the last U,V pair is whole).
    pub fn from_strided(
        src: &[u8],
        width: u32,
        height: u32,
        stride: usize,
        chroma: Chroma,
        matrix: Matrix,
        range: Range,
    ) -> Option<Yuv420> {
        let (w, h) = (width as usize, height as usize);
        if w == 0
            || h == 0
            || stride < w
            || (chroma == Chroma::Interleaved && stride < w.div_ceil(2) * 2)
            || (chroma == Chroma::Planar && !stride.is_multiple_of(2))
            || src.len() < chroma.size(w, h, stride)
        {
            return None;
        }
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut data = Vec::with_capacity(Self::size(w, h));
        let (y, c) = src.split_at(stride * h);
        y.chunks(stride).for_each(|row| data.extend_from_slice(&row[..w]));
        match chroma {
            Chroma::Interleaved => c.chunks(stride).take(ch).for_each(|row| data.extend_from_slice(&row[..cw * 2])),
            Chroma::Planar => {
                let cs = stride / 2;
                let (u, v) = c.split_at(cs * ch);
                for plane in [u, v] {
                    plane.chunks(cs).take(ch).for_each(|row| data.extend_from_slice(&row[..cw]));
                }
            }
        }
        Some(Yuv420 { width, height, chroma, matrix, range, data: data.into(), bgra: OnceLock::new() })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn chroma(&self) -> Chroma {
        self.chroma
    }

    pub fn matrix(&self) -> Matrix {
        self.matrix
    }

    pub fn range(&self) -> Range {
        self.range
    }

    /// The planes, tightly packed (see [`Yuv420`]).
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The planes as `sim_core::yuv` repacks them for a camera HAL.
    pub fn planes(&self) -> sim_core::yuv::Planes<'_> {
        let (y, c) = self.data.split_at(self.width as usize * self.height as usize);
        match self.chroma {
            Chroma::Interleaved => sim_core::yuv::Planes::Nv12 { y, uv: c },
            Chroma::Planar => {
                let (u, v) = c.split_at(c.len() / 2);
                sim_core::yuv::Planes::I420 { y, u, v }
            }
        }
    }

    /// Whether the picture was converted to BGRA yet (by [`Yuv420::bgra`]).
    pub fn converted(&self) -> bool {
        self.bgra.get().is_some()
    }

    /// The picture as opaque BGRA, converted on the first call and shared after.
    pub fn bgra(&self) -> Arc<[u8]> {
        self.bgra
            .get_or_init(|| {
                let (w, h) = (self.width as usize, self.height as usize);
                let cw = w.div_ceil(2);
                let (y, c) = self.data.split_at(w * h);
                let (c_stride, v_at) = match self.chroma {
                    Chroma::Interleaved => (cw * 2, 0),
                    Chroma::Planar => (cw, cw * h.div_ceil(2)),
                };
                let layout = Layout { y, y_stride: w, c, c_stride, chroma: self.chroma, v_at };
                convert(&layout, w, h, self.matrix, self.range).into()
            })
            .clone()
    }

    /// This picture scaled to `width`x`height` as [`crate::frame::fill`] scales BGRA (cover the
    /// frame, crop the overflow equally, nearest neighbor), each chroma sample taken from under
    /// the top-left pixel of its 2x2 block. Stays planar: nothing is converted.
    pub fn fill(&self, width: u32, height: u32) -> Yuv420 {
        let (sw, sh, dw, dh) = (self.width as usize, self.height as usize, width as usize, height as usize);
        let (columns, rows) = crate::frame::sample_map(self.width, self.height, width, height);
        let (scw, sch, dcw, dch) = (sw.div_ceil(2), sh.div_ceil(2), dw.div_ceil(2), dh.div_ceil(2));
        let mut data = Vec::with_capacity(Self::size(dw, dh));
        let (y, c) = self.data.split_at(sw * sh);
        for &sy in &rows {
            let row = &y[sy * sw..][..sw];
            data.extend(columns.iter().map(|&sx| row[sx]));
        }
        // The source chroma under each destination block's top-left pixel.
        let c_columns: Vec<usize> = (0..dcw).map(|cx| columns[2 * cx] / 2).collect();
        let c_rows = (0..dch).map(|cy| rows[2 * cy] / 2);
        match self.chroma {
            Chroma::Interleaved => {
                for cy in c_rows {
                    let row = &c[cy * scw * 2..][..scw * 2];
                    data.extend(c_columns.iter().flat_map(|&cx| [row[2 * cx], row[2 * cx + 1]]));
                }
            }
            Chroma::Planar => {
                let c_rows: Vec<usize> = c_rows.collect();
                for plane in c.chunks_exact(scw * sch) {
                    for &cy in &c_rows {
                        let row = &plane[cy * scw..][..scw];
                        data.extend(c_columns.iter().map(|&cx| row[cx]));
                    }
                }
            }
        }
        Yuv420 { width, height, chroma: self.chroma, matrix: self.matrix, range: self.range, data: data.into(), bgra: OnceLock::new() }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 4:2:0 picture of `width`x`height` from per-pixel luma and per-block chroma, in `layout`
    /// with Y rows `stride` apart (padding 0xee).
    pub(crate) fn picture(
        layout: Chroma,
        width: usize,
        height: usize,
        stride: usize,
        y: impl Fn(usize, usize) -> u8,
        uv: impl Fn(usize, usize) -> (u8, u8),
    ) -> Vec<u8> {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let mut out = vec![0xee; stride * height];
        for row in 0..height {
            for col in 0..width {
                out[row * stride + col] = y(col, row);
            }
        }
        match layout {
            Chroma::Interleaved => {
                let mut c = vec![0xee; stride * ch];
                for row in 0..ch {
                    for col in 0..cw {
                        (c[row * stride + 2 * col], c[row * stride + 2 * col + 1]) = uv(col, row);
                    }
                }
                out.extend(c);
            }
            Chroma::Planar => {
                let cs = stride / 2;
                let (mut u, mut v) = (vec![0xee; cs * ch], vec![0xee; cs * ch]);
                for row in 0..ch {
                    for col in 0..cw {
                        (u[row * cs + col], v[row * cs + col]) = uv(col, row);
                    }
                }
                out.extend(u);
                out.extend(v);
            }
        }
        out
    }

    /// A tight picture: `picture` with a stride of the width (an even one for I420).
    pub(crate) fn tight(
        layout: Chroma,
        width: u32,
        height: u32,
        y: impl Fn(usize, usize) -> u8,
        uv: impl Fn(usize, usize) -> (u8, u8),
    ) -> Yuv420 {
        let stride = (width as usize).next_multiple_of(2);
        let src = picture(layout, width as usize, height as usize, stride, y, uv);
        Yuv420::from_strided(&src, width, height, stride, layout, Matrix::Bt601, Range::Limited).unwrap_or_else(|| panic!("a picture"))
    }

    pub(crate) fn close(got: &[u8], want: [u8; 4], tolerance: u8) -> bool {
        got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= tolerance)
    }

    #[test]
    fn nv12_and_i420_convert_with_both_matrices_and_ranges() {
        // (Y, U, V) and the color each matrix and range gives, as BGRA.
        let cases = [
            (Matrix::Bt601, Range::Limited, (16, 128, 128), [0, 0, 0, 255]),
            (Matrix::Bt601, Range::Limited, (235, 128, 128), [255, 255, 255, 255]),
            (Matrix::Bt601, Range::Limited, (81, 90, 240), [0, 0, 255, 255]), // red
            (Matrix::Bt601, Range::Limited, (145, 54, 34), [0, 255, 0, 255]), // green
            (Matrix::Bt601, Range::Limited, (41, 240, 110), [255, 0, 0, 255]), // blue
            (Matrix::Bt709, Range::Limited, (63, 102, 240), [0, 0, 255, 255]), // red
            (Matrix::Bt709, Range::Limited, (173, 42, 26), [0, 255, 0, 255]), // green
            (Matrix::Bt709, Range::Limited, (32, 240, 118), [255, 0, 0, 255]), // blue
            (Matrix::Bt601, Range::Full, (0, 128, 128), [0, 0, 0, 255]),
            (Matrix::Bt601, Range::Full, (255, 128, 128), [255, 255, 255, 255]),
            (Matrix::Bt601, Range::Full, (76, 85, 255), [0, 0, 255, 255]), // red (JPEG's YCbCr)
            (Matrix::Bt601, Range::Full, (150, 44, 21), [0, 255, 0, 255]), // green
            (Matrix::Bt601, Range::Full, (29, 255, 107), [255, 0, 0, 255]), // blue
            (Matrix::Bt709, Range::Full, (54, 99, 255), [0, 0, 255, 255]), // red
            (Matrix::Bt709, Range::Full, (182, 30, 12), [0, 255, 0, 255]), // green
            (Matrix::Bt709, Range::Full, (18, 255, 116), [255, 0, 0, 255]), // blue
        ];
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            for (matrix, range, (y, u, v), bgra) in cases {
                let src = picture(layout, 4, 2, 4, |_, _| y, |_, _| (u, v));
                let px = planar_to_bgra(&src, 4, 2, 4, layout, matrix, range).unwrap_or_default();
                assert_eq!(px.len(), 4 * 2 * 4);
                for (i, got) in px.as_chunks::<4>().0.iter().enumerate() {
                    assert!(close(got, bgra, 3), "{layout:?} {matrix:?} {range:?} {:?} pixel {i}: {got:?}, want {bgra:?}", (y, u, v));
                }
                // A tight picture converts the same.
                let tight = Yuv420::from_strided(&src, 4, 2, 4, layout, matrix, range).unwrap_or_else(|| panic!("tight"));
                assert_eq!(&*tight.bgra(), &px[..], "{layout:?} {matrix:?} {range:?}");
            }
        }
        // Out-of-range luma clamps instead of wrapping.
        let src = picture(Chroma::Interleaved, 2, 2, 2, |_, _| 255, |_, _| (128, 128));
        let px = planar_to_bgra(&src, 2, 2, 2, Chroma::Interleaved, Matrix::Bt601, Range::Limited).unwrap_or_default();
        assert_eq!(px[..4], [255, 255, 255, 255]);
    }

    #[test]
    fn odd_nv12_width_needs_a_stride_that_holds_the_last_pair() {
        let (matrix, range) = (Matrix::Bt601, Range::Limited);
        // 5x3 at stride 5: a chroma row has 5 bytes but needs 6, so the layout is refused, not sliced.
        let src = vec![0x80u8; 5 * 3 + 5 * 2];
        assert!(Yuv420::from_strided(&src, 5, 3, 5, Chroma::Interleaved, matrix, range).is_none());
        // The same picture at stride 6 is whole, and 7 (padded) gives the same planes.
        let luma = |x: usize, y: usize| (16 + 10 * y + x) as u8;
        let uv = |cx: usize, cy: usize| ((10 * cx + cy) as u8, (100 + 10 * cx + cy) as u8);
        let at6 = picture(Chroma::Interleaved, 5, 3, 6, luma, uv);
        let at7 = picture(Chroma::Interleaved, 5, 3, 7, luma, uv);
        let a = Yuv420::from_strided(&at6, 5, 3, 6, Chroma::Interleaved, matrix, range).unwrap_or_else(|| panic!("stride 6"));
        let b = Yuv420::from_strided(&at7, 5, 3, 7, Chroma::Interleaved, matrix, range).unwrap_or_else(|| panic!("stride 7"));
        assert_eq!(a, b);
        assert_eq!(&a.data()[15..21], &[0, 100, 10, 110, 20, 120]);
    }

    #[test]
    fn tight_copies_drop_the_row_padding_and_keep_each_plane() {
        let uv = |cx: usize, cy: usize| ((10 * cx + cy) as u8, (100 + 10 * cx + cy) as u8);
        let luma = |x: usize, y: usize| (16 + 10 * y + x) as u8;
        // 5x3 NV12 with 8-byte rows: three chroma columns, two chroma rows.
        let nv12 = picture(Chroma::Interleaved, 5, 3, 8, luma, uv);
        let p = Yuv420::from_strided(&nv12, 5, 3, 8, Chroma::Interleaved, Matrix::Bt601, Range::Limited).unwrap_or_else(|| panic!("nv12"));
        assert_eq!(p.data().len(), Yuv420::size(5, 3));
        assert_eq!(&p.data()[..5], &[16, 17, 18, 19, 20]);
        assert_eq!(&p.data()[10..15], &[36, 37, 38, 39, 40]);
        assert_eq!(&p.data()[15..21], &[0, 100, 10, 110, 20, 120], "U,V pairs, a row of three");
        assert_eq!(&p.data()[21..], &[1, 101, 11, 111, 21, 121]);
        // The same picture as I420 with 6-byte rows (chroma rows of 3).
        let i420 = picture(Chroma::Planar, 5, 3, 6, luma, uv);
        let q = Yuv420::from_strided(&i420, 5, 3, 6, Chroma::Planar, Matrix::Bt601, Range::Limited).unwrap_or_else(|| panic!("i420"));
        assert_eq!(&q.data()[..15], &p.data()[..15]);
        assert_eq!(&q.data()[15..], &[0, 10, 20, 1, 11, 21, 100, 110, 120, 101, 111, 121], "the U plane, then the V plane");
        assert_eq!(p.bgra(), q.bgra(), "both layouts are the same picture");
        assert!(matches!(q.planes(), sim_core::yuv::Planes::I420 { u, v, .. } if u.len() == 6 && v.len() == 6));
        assert!(matches!(p.planes(), sim_core::yuv::Planes::Nv12 { uv, .. } if uv.len() == 12));
        // Short buffers and odd I420 strides are refused.
        assert!(Yuv420::from_strided(&nv12[..nv12.len() - 3], 5, 3, 8, Chroma::Interleaved, Matrix::Bt601, Range::Limited).is_none());
        assert!(Yuv420::from_strided(&i420, 5, 3, 5, Chroma::Planar, Matrix::Bt601, Range::Limited).is_none());
        assert!(Yuv420::from_strided(&nv12, 0, 3, 8, Chroma::Interleaved, Matrix::Bt601, Range::Limited).is_none());
        assert!(Yuv420::new(2, 2, Chroma::Planar, Matrix::Bt601, Range::Limited, vec![0; 5]).is_err());
        assert!(Yuv420::new(2, 2, Chroma::Planar, Matrix::Bt601, Range::Limited, vec![0; 6]).is_ok());
    }

    #[test]
    fn the_conversion_runs_once_and_is_shared() {
        let p = tight(Chroma::Interleaved, 4, 4, |_, _| 128, |_, _| (128, 128));
        assert!(!p.converted());
        let a = p.bgra();
        assert!(p.converted());
        assert!(Arc::ptr_eq(&a, &p.bgra()));
        let same = tight(Chroma::Interleaved, 4, 4, |_, _| 128, |_, _| (128, 128));
        assert_eq!(p, same, "converted or not, the same picture");
    }

    #[test]
    fn fill_scales_the_planes_as_bgra_fill_scales_pixels() {
        // 8x4, each 2x2 block its own luma and chroma.
        let luma = |x: usize, y: usize| (16 + 20 * (x / 2) + 80 * (y / 2)) as u8;
        let uv = |cx: usize, cy: usize| ((60 + 30 * cx) as u8, (200 - 40 * cy) as u8);
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            let p = tight(layout, 8, 4, luma, uv);
            for (w, h) in [(8, 4), (4, 4), (4, 2), (16, 8), (2, 2), (6, 4), (5, 3), (3, 7)] {
                let fitted = p.fill(w, h);
                assert_eq!((fitted.width(), fitted.height(), fitted.chroma()), (w, h, layout));
                assert_eq!(fitted.data().len(), Yuv420::size(w as usize, h as usize));
                assert!(!fitted.converted(), "fitting converts nothing");
                // Each block is one color, so where the destination's blocks fall on whole source
                // blocks (a crop by whole blocks, a doubling) the BGRA scaled matches.
                if [(8, 4), (4, 4), (16, 8)].contains(&(w, h)) {
                    let want = crate::frame::fill(8, 4, &p.bgra(), w, h);
                    assert_eq!(&*fitted.bgra(), &want[..], "{layout:?} at {w}x{h}");
                }
            }
            assert_eq!(p.fill(8, 4), p, "the same size is a copy");
        }
    }

    #[test]
    fn fill_crops_both_planes_from_the_same_window() {
        // 8x2 into 2x2: the middle quarter survives, luma and chroma alike.
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            let p = tight(layout, 8, 2, |x, _| (16 + 10 * x) as u8, |cx, _| ((50 + cx) as u8, (150 + cx) as u8));
            let f = p.fill(2, 2);
            let y = &f.data()[..4];
            assert_eq!(y, &[16 + 30, 16 + 40, 16 + 30, 16 + 40], "{layout:?}");
            let chroma = match f.planes() {
                sim_core::yuv::Planes::Nv12 { uv, .. } => (uv[0], uv[1]),
                sim_core::yuv::Planes::I420 { u, v, .. } => (u[0], v[0]),
            };
            assert_eq!(chroma, (51, 151), "{layout:?}: the chroma of source pixel 3, block 1");
        }
    }
}
