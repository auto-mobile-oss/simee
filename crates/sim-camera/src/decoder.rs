//! What the video decoders have in common: `movie` (Linux only, so no link) feeds them a file's samples and [`crate::codec`] an app's.

use crate::error::{Error, Result};

/// One decoded picture: tight 8-bit I420 planes (Y, then U, then V), both sides even.
pub(crate) struct Yuv {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A decoder of a coded format: one unit in (an H.264 or HEVC access unit as Annex B, a VP9
/// frame or superframe, an AV1 temporal unit), pictures in display order out, possibly late (a
/// stream with B-frames holds pictures back until `flush`).
pub(crate) trait VideoDecoder: Send {
    /// Forgets everything decoded: the next unit starts a stream.
    fn reset(&mut self) -> Result<()>;
    /// Feeds one unit; the pictures released by it, in display order.
    fn decode(&mut self, unit: &[u8]) -> Result<Vec<Yuv>>;
    /// The pictures still held back, in display order.
    fn flush(&mut self) -> Result<Vec<Yuv>>;
    /// The decoder drops a picture it can't decode instead of releasing it, and releases each
    /// picture of a stream without B-frames as its unit is fed (OpenH264). Such a stream then
    /// stamps each picture with the sample just fed, so a dropped picture doesn't shift the times
    /// after it. Otherwise (a decoder that may hold pictures back, as the HEVC bumping process
    /// does) each picture is stamped with the earliest time fed and not yet shown.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code, reason = "a file's: a Mac plays those with AVFoundation"))]
    fn drops_pictures(&self) -> bool {
        false
    }
}

/// Runs a call into a decoder of this crate's dependencies on an untrusted file's data: a panic
/// in it is that frame failing (the player then restarts the decoder, as after any failed
/// frame), not the end of the capture thread or of the emulator linking this crate.
#[cfg_attr(
    not(all(unix, any(feature = "hevc", feature = "vp8", feature = "vp9", feature = "av1"))),
    allow(dead_code, reason = "the hevc, vp9 and av1 decoders' (and the tests')")
)]
pub(crate) fn guarded<T>(codec: &str, call: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call))
        .unwrap_or_else(|_| Err(Error::Capture(format!("the {codec} decoder failed on a frame (it panicked)"))))
}

/// One plane of a decoded picture as a decoder hands it out.
#[cfg_attr(
    not(all(unix, feature = "hevc", feature = "vp9", feature = "av1")),
    allow(dead_code, reason = "the hevc, vp9 and av1 decoders' (and the tests'): a build without one leaves part unused")
)]
#[derive(Clone, Copy)]
pub(crate) enum Samples<'a> {
    /// A byte a sample (8 bits).
    Bytes(&'a [u8]),
    /// A `u16` a sample (more than 8 bits).
    Wide(&'a [u16]),
    /// Two bytes a sample, little-endian (more than 8 bits).
    WideLe(&'a [u8]),
}

#[cfg_attr(
    not(all(unix, feature = "hevc", feature = "vp9", feature = "av1")),
    allow(dead_code, reason = "the hevc, vp9 and av1 decoders' (and the tests'): a build without one leaves part unused")
)]
impl Samples<'_> {
    fn at(&self, i: usize) -> Option<u16> {
        match self {
            Samples::Bytes(b) => b.get(i).map(|&v| u16::from(v)),
            Samples::Wide(w) => w.get(i).copied(),
            Samples::WideLe(b) => b.get(2 * i..2 * i + 2).map(|p| u16::from_le_bytes([p[0], p[1]])),
        }
    }
}

/// A decoded picture's planes, to be copied out as a tight 8-bit I420 [`Yuv`].
#[cfg_attr(
    not(all(unix, feature = "hevc", feature = "vp9", feature = "av1")),
    allow(dead_code, reason = "the hevc, vp9 and av1 decoders' (and the tests'): a build without one leaves part unused")
)]
pub(crate) struct Planes<'a> {
    pub width: usize,
    pub height: usize,
    /// Y, U and V, each with its row stride in samples.
    pub planes: [(Samples<'a>, usize); 3],
    /// Bits per sample (8 to 16): deeper samples are cut to their top 8 bits.
    pub depth: u32,
    /// How many times each chroma plane is halved across and down: (1, 1) for 4:2:0, (1, 0) for
    /// 4:2:2, (0, 0) for 4:4:4. A plane fuller than 4:2:0 is sampled at every other pixel.
    pub subsampling: (u32, u32),
}

#[cfg_attr(
    not(all(unix, feature = "hevc", feature = "vp9", feature = "av1")),
    allow(dead_code, reason = "the hevc, vp9 and av1 decoders' (and the tests'): a build without one leaves part unused")
)]
impl Planes<'_> {
    /// The picture as tight 8-bit I420, an odd side cropped by one; `None` when a plane is
    /// shorter than its size or the picture is empty.
    pub(crate) fn to_i420(&self) -> Option<Yuv> {
        let (w, h) = (self.width & !1, self.height & !1);
        if w == 0 || h == 0 || !(8..=16).contains(&self.depth) || self.subsampling.0 > 1 || self.subsampling.1 > 1 {
            return None;
        }
        let mut data = Vec::with_capacity(w * h * 3 / 2);
        let (ys, ystride) = self.planes[0];
        if let (Samples::Bytes(y), true) = (ys, self.depth == 8) {
            for row in 0..h {
                data.extend_from_slice(y.get(row * ystride..row * ystride + w)?);
            }
        } else {
            self.copy(ys, ystride, w, h, |x| x, |y| y, &mut data)?;
        }
        let (sx, sy) = self.subsampling;
        for &(plane, stride) in &self.planes[1..] {
            match (plane, self.depth, self.subsampling) {
                (Samples::Bytes(p), 8, (1, 1)) => {
                    for row in 0..h / 2 {
                        data.extend_from_slice(p.get(row * stride..row * stride + w / 2)?);
                    }
                }
                _ => self.copy(plane, stride, w / 2, h / 2, |x| (2 * x) >> sx, |y| (2 * y) >> sy, &mut data)?,
            }
        }
        Some(Yuv { width: w as u32, height: h as u32, data })
    }

    /// Appends `w` by `h` samples of `plane`, sample (x, y) read at (`col(x)`, `row(y)`) and cut
    /// to 8 bits.
    #[allow(clippy::too_many_arguments, reason = "one plane's geometry")]
    fn copy(
        &self,
        plane: Samples<'_>,
        stride: usize,
        w: usize,
        h: usize,
        col: impl Fn(usize) -> usize,
        row: impl Fn(usize) -> usize,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        let shift = self.depth - 8;
        for y in 0..h {
            let start = row(y) * stride;
            for x in 0..w {
                out.push((plane.at(start + col(x))? >> shift) as u8);
            }
        }
        Some(())
    }
}
