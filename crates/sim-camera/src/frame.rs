//! Frames as sources produce them: tightly packed BGRA, or planar 4:2:0 YUV from a camera or
//! decoder that delivers it ([`Pixels`]), behind an `Arc`, so a frame fanned out to many
//! subscribers (and a still source that repeats one image) is never copied. A planar frame is
//! converted to BGRA only when a consumer asks ([`CameraFrame::bgra`]), once for all of them.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::error::{Error, Result};
use crate::yuv::Yuv420;

/// The size and rate a consumer asks a source for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl FrameSpec {
    pub const MIN_SIDE: u32 = 32;
    pub const MAX_SIDE: u32 = 8192;
    pub const MAX_FPS: u32 = 240;

    /// A checked spec: each side 32..=8192 pixels, 1..=240 fps.
    pub fn new(width: u32, height: u32, fps: u32) -> Result<FrameSpec> {
        let side = Self::MIN_SIDE..=Self::MAX_SIDE;
        if !side.contains(&width) || !side.contains(&height) {
            return Err(Error::Invalid(format!(
                "frame size {width}x{height} is out of range ({}..={} per side)",
                Self::MIN_SIDE,
                Self::MAX_SIDE
            )));
        }
        if !(1..=Self::MAX_FPS).contains(&fps) {
            return Err(Error::Invalid(format!("frame rate {fps} is out of range (1..={})", Self::MAX_FPS)));
        }
        Ok(FrameSpec { width, height, fps })
    }

    /// The time between frames.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(1) / self.fps.max(1)
    }

    /// Pixels per frame, for picking the largest of several requests.
    pub fn area(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

impl Default for FrameSpec {
    /// VGA at 30 fps: what the goldfish camera HAL and most webcams offer first.
    fn default() -> FrameSpec {
        FrameSpec { width: 640, height: 480, fps: 30 }
    }
}

/// When a frame is produced: its number in the capture, its time since the capture started, and
/// the wall clock (drawn into the test card, so a consumer can measure end-to-end latency).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    pub seq: u64,
    pub pts: Duration,
    pub wall: SystemTime,
}

impl Tick {
    /// The first tick of a capture started now.
    pub fn start() -> Tick {
        Tick { seq: 0, pts: Duration::ZERO, wall: SystemTime::now() }
    }
}

/// A frame's pixels: opaque BGRA, top row first, `width * 4` bytes per row; or a planar 4:2:0
/// picture with its matrix and range ([`Yuv420`]), as a YUV camera or a video decoder made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pixels {
    Bgra(Arc<[u8]>),
    Yuv(Arc<Yuv420>),
}

impl Pixels {
    /// Whether both are the same buffer (not merely equal pixels).
    pub fn ptr_eq(&self, other: &Pixels) -> bool {
        match (self, other) {
            (Pixels::Bgra(a), Pixels::Bgra(b)) => Arc::ptr_eq(a, b),
            (Pixels::Yuv(a), Pixels::Yuv(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// One frame: its size, its pixels and when it was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    pub tick: Tick,
}

impl CameraFrame {
    /// A BGRA frame: `bgra` is `width * height * 4` bytes, top row first.
    pub fn new(width: u32, height: u32, bgra: impl Into<Arc<[u8]>>, tick: Tick) -> CameraFrame {
        CameraFrame { width, height, pixels: Pixels::Bgra(bgra.into()), tick }
    }

    /// A planar frame, its size the picture's.
    pub fn yuv(yuv: impl Into<Arc<Yuv420>>, tick: Tick) -> CameraFrame {
        let yuv = yuv.into();
        CameraFrame { width: yuv.width(), height: yuv.height(), pixels: Pixels::Yuv(yuv), tick }
    }

    /// The frame as BGRA: its own pixels, or a planar frame converted (once; every clone of the
    /// frame shares the conversion).
    pub fn bgra(&self) -> Arc<[u8]> {
        match &self.pixels {
            Pixels::Bgra(bgra) => bgra.clone(),
            Pixels::Yuv(yuv) => yuv.bgra(),
        }
    }

    /// The planar picture, when the frame is one.
    pub fn planar(&self) -> Option<&Yuv420> {
        match &self.pixels {
            Pixels::Yuv(yuv) => Some(yuv),
            Pixels::Bgra(_) => None,
        }
    }

    /// The BGRA bytes of pixel (x, y).
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        let bgra = self.bgra();
        [bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]]
    }

    /// This frame as RGBA, for a PNG preview (`sim_core::frame::encode_png`).
    pub fn to_rgba(&self) -> sim_core::frame::Frame {
        let (w, h) = (self.width as usize, self.height as usize);
        let rgba = sim_core::pixels::bgra_to_rgba(&self.bgra(), w, h, w * 4).unwrap_or_default();
        sim_core::frame::Frame { width: self.width, height: self.height, rgba }
    }

    /// This frame at another size, or itself (sharing its pixels) when the size already matches.
    /// A planar frame stays planar: its planes are scaled, nothing is converted.
    pub fn fit(&self, width: u32, height: u32) -> CameraFrame {
        if (width, height) == (self.width, self.height) {
            return self.clone();
        }
        let pixels = match &self.pixels {
            Pixels::Bgra(bgra) => Pixels::Bgra(fill(self.width, self.height, bgra, width, height).into()),
            Pixels::Yuv(yuv) => Pixels::Yuv(Arc::new(yuv.fill(width, height))),
        };
        CameraFrame { width, height, pixels, tick: self.tick }
    }
}

/// One picture's pixels fitted to other sizes, by size (`(width, height)`), made once each.
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
pub(crate) type Fitted = Vec<((u32, u32), Arc<[u8]>)>;

/// The source pixel each destination column and row samples when `src_w`x`src_h` fills
/// `dst_w`x`dst_h` (see [`fill`]): column indices, then row indices.
pub(crate) fn sample_map(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (Vec<usize>, Vec<usize>) {
    // The visible window of the source: as wide as the destination's aspect ratio allows.
    let (sw, sh, dw, dh) = (u64::from(src_w), u64::from(src_h), u64::from(dst_w), u64::from(dst_h));
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return (vec![0; dst_w as usize], vec![0; dst_h as usize]);
    }
    let (win_w, win_h) = if sw * dh > dw * sh { ((sh * dw / dh).max(1), sh) } else { (sw, (sw * dh / dw).max(1)) };
    let (x0, y0) = ((sw - win_w) / 2, (sh - win_h) / 2);
    let columns = (0..dw).map(|x| (x0 + x * win_w / dw) as usize).collect();
    let rows = (0..dh).map(|y| (y0 + y * win_h / dh) as usize).collect();
    (columns, rows)
}

/// Scales 4-byte pixels to `dst_w`x`dst_h` the way a camera fills its sensor: keep the aspect
/// ratio, cover the whole frame, and crop the overflow equally from both sides (nearest
/// neighbor; sources here are test patterns and stills, where speed matters more than filtering).
pub fn fill(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    if src_w == 0 || src_h == 0 || src.len() < src_w as usize * src_h as usize * 4 {
        return out;
    }
    let (columns, rows) = sample_map(src_w, src_h, dst_w, dst_h);
    for (row, &sy) in out.chunks_exact_mut(dst_w as usize * 4).zip(&rows) {
        let src_row = &src[sy * src_w as usize * 4..][..src_w as usize * 4];
        for (px, &sx) in row.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            px.copy_from_slice(&src_row[sx * 4..sx * 4 + 4]);
        }
    }
    out
}

/// Copies `height` rows of `width` 4-byte pixels, `stride` bytes apart, into tight rows turned
/// `quarter_turns` times clockwise (a recording's rotation, applied so it plays upright). Returns
/// the turned width and height with the pixels; `None` when `src` is shorter than it claims.
pub fn turn(src: &[u8], stride: usize, width: u32, height: u32, quarter_turns: u8) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (width as usize, height as usize);
    if stride < w * 4 || src.len() < stride * h.saturating_sub(1) + w * 4 {
        return None;
    }
    let rows = || src.chunks(stride).take(h).map(|row| &row[..w * 4]);
    let turns = quarter_turns % 4;
    if turns == 0 {
        let mut out = Vec::with_capacity(w * h * 4);
        rows().for_each(|row| out.extend_from_slice(row));
        return Some((width, height, out));
    }
    let (out_w, out_h) = if turns == 2 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; w * h * 4];
    for (y, row) in rows().enumerate() {
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            // Where source pixel (x, y) lands, turned clockwise.
            let (ox, oy) = match turns {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let at = (oy * out_w + ox) * 4;
            out[at..at + 4].copy_from_slice(px);
        }
    }
    Some((out_w as u32, out_h as u32, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3x2 image of pixel numbers (`[n, 0, 0, 255]`), rows padded to 16 bytes.
    fn numbered() -> Vec<u8> {
        let mut src = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                src.extend_from_slice(&[y * 3 + x, 0, 0, 255]);
            }
            src.extend_from_slice(&[0xee; 4]);
        }
        src
    }

    fn numbers(px: &[u8]) -> Vec<u8> {
        px.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }

    #[test]
    fn turns_rotate_clockwise_and_drop_the_row_padding() {
        // 0 1 2
        // 3 4 5
        let src = numbered();
        let at = |turns| turn(&src, 16, 3, 2, turns).map(|(w, h, px)| (w, h, numbers(&px)));
        assert_eq!(at(0), Some((3, 2, vec![0, 1, 2, 3, 4, 5])));
        assert_eq!(at(1), Some((2, 3, vec![3, 0, 4, 1, 5, 2])), "a quarter turn: the left column becomes the top row");
        assert_eq!(at(2), Some((3, 2, vec![5, 4, 3, 2, 1, 0])));
        assert_eq!(at(3), Some((2, 3, vec![2, 5, 1, 4, 0, 3])));
        assert_eq!(at(4), at(0), "four turns are none");
        assert_eq!(turn(&src[..20], 16, 3, 2, 0), None, "shorter than it claims");
        assert_eq!(turn(&src, 8, 3, 2, 0), None, "rows shorter than the width");
    }

    #[test]
    fn specs_are_range_checked() {
        assert!(FrameSpec::new(640, 480, 30).is_ok());
        assert!(FrameSpec::new(16, 480, 30).is_err());
        assert!(FrameSpec::new(640, 9000, 30).is_err());
        assert!(FrameSpec::new(640, 480, 0).is_err());
        assert!(FrameSpec::new(640, 480, 241).is_err());
        assert_eq!(FrameSpec::default().interval(), Duration::from_nanos(33_333_333));
    }

    #[test]
    fn fill_crops_the_overflow_from_both_sides() {
        // 4x2, both rows red, green, blue, white (BGRA). Into a square, the middle two columns
        // survive.
        let row = [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255];
        let src = row.repeat(2);
        let out = fill(4, 2, &src, 2, 2);
        assert_eq!(&out[0..4], &[0, 255, 0, 255]);
        assert_eq!(&out[4..8], &[255, 0, 0, 255]);
        assert_eq!(&out[8..16], &out[0..8]);
        // Scaling up repeats pixels; a 1-row source fills every row.
        let up = fill(4, 1, &row, 8, 2);
        assert_eq!(&up[0..8], &[0, 0, 255, 255, 0, 0, 255, 255]);
        assert_eq!(&up[32..64], &up[0..32]);
    }

    #[test]
    fn fit_shares_pixels_when_the_size_matches() {
        let frame = CameraFrame::new(2, 1, vec![1; 8], Tick::start());
        assert!(frame.fit(2, 1).pixels.ptr_eq(&frame.pixels));
        let big = frame.fit(4, 2);
        assert_eq!((big.width, big.height, big.bgra().len()), (4, 2, 32));
        assert_eq!(frame.to_rgba().rgba, [1, 1, 1, 255].repeat(2), "opaque RGBA");
        assert!(frame.planar().is_none());
    }

    #[test]
    fn a_planar_frame_fits_as_planes_and_converts_once_on_demand() {
        use crate::yuv::{Chroma, tests::tight};
        let yuv = Arc::new(tight(Chroma::Interleaved, 8, 4, |x, _| (16 + 20 * x) as u8, |_, _| (128, 128)));
        let frame = CameraFrame::yuv(yuv.clone(), Tick::start());
        assert_eq!((frame.width, frame.height), (8, 4));
        assert!(frame.fit(8, 4).pixels.ptr_eq(&frame.pixels), "the same size shares the planes");
        let small = frame.fit(4, 4);
        assert_eq!((small.width, small.height), (4, 4));
        let planes = small.planar().unwrap_or_else(|| panic!("still planar"));
        assert_eq!((planes.width(), planes.height(), planes.converted()), (4, 4, false));
        assert!(!yuv.converted(), "nothing converted yet");
        let copy = frame.clone();
        let a = frame.bgra();
        assert!(Arc::ptr_eq(&a, &copy.bgra()), "every clone shares the one conversion");
        assert_eq!(a.len(), 8 * 4 * 4);
        assert_eq!(frame.pixel(0, 0), [0, 0, 0, 255], "luma 16 is black");
        assert_eq!(small.pixel(0, 0), frame.pixel(2, 0), "the crop keeps the middle");
        assert!(!frame.pixels.ptr_eq(&CameraFrame::new(8, 4, a, Tick::start()).pixels), "BGRA is another buffer");
    }

    #[test]
    fn sample_maps_cover_the_frame_and_crop_equally() {
        assert_eq!(sample_map(4, 2, 2, 2), (vec![1, 2], vec![0, 1]));
        assert_eq!(sample_map(4, 4, 8, 2), (vec![0, 0, 1, 1, 2, 2, 3, 3], vec![1, 1]));
        assert_eq!(sample_map(0, 4, 2, 2), (vec![0, 0], vec![0, 0]), "an empty source");
    }
}
