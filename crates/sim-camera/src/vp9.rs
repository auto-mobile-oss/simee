//! VP9 for `video:` files on Linux: `rusty_vp9`, a pure-Rust decoder (the `vp9` feature), behind
//! the [`VideoDecoder`] trait the movie decoder feeds. A sample is one frame or a superframe (a
//! hidden reference and the frame shown), and the decoder shows at most one picture for it.

use rusty_vp9::{DecodedFrame, Error as Vp9Error, Vp9Decoder};

use crate::decoder::{Planes, Samples, VideoDecoder, Yuv, guarded};
use crate::error::{Error, Result};

/// `rusty_vp9` as a [`VideoDecoder`].
pub(crate) struct Vp9 {
    decoder: Vp9Decoder,
}

impl Vp9 {
    pub(crate) fn new() -> Vp9 {
        Vp9 { decoder: Vp9Decoder::new() }
    }

    /// The pictures the decoder has ready, until it needs more input or has none left.
    fn take(&mut self) -> Result<Vec<Yuv>> {
        let mut out = Vec::new();
        loop {
            match self.decoder.next_frame() {
                Ok(frame) => out.push(copy_out(&frame)?),
                Err(Vp9Error::Again | Vp9Error::Eof) => return Ok(out),
                Err(e) => return Err(failed("a frame doesn't decode", e)),
            }
        }
    }
}

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Capture(format!("the VP9 decoder: {what}: {e}"))
}

/// A decoded picture as tight 8-bit I420. Its planes are tight at their strides, a byte a sample
/// at 8 bits and two (little-endian) deeper.
fn copy_out(frame: &DecodedFrame) -> Result<Yuv> {
    let wide = frame.bit_depth > 8;
    let plane = |i: usize| -> (Samples<'_>, usize) {
        let bytes = frame.planes.get(i).map_or(&[][..], Vec::as_slice);
        let stride = frame.strides.get(i).copied().unwrap_or(0);
        if wide { (Samples::WideLe(bytes), stride / 2) } else { (Samples::Bytes(bytes), stride) }
    };
    Planes {
        width: frame.width as usize,
        height: frame.height as usize,
        planes: [plane(0), plane(1), plane(2)],
        depth: frame.bit_depth,
        subsampling: (frame.subsampling_x, frame.subsampling_y),
    }
    .to_i420()
    .ok_or_else(|| {
        failed(
            "a picture isn't one this host shows",
            format!(
                "{}x{}, subsampling {}x{}, {} bits",
                frame.width, frame.height, frame.subsampling_x, frame.subsampling_y, frame.bit_depth
            ),
        )
    })
}

impl VideoDecoder for Vp9 {
    fn reset(&mut self) -> Result<()> {
        self.decoder = Vp9Decoder::new();
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<Yuv>> {
        guarded("VP9", || {
            self.decoder.push(unit, None).map_err(|e| failed("a frame doesn't decode", e))?;
            self.take()
        })
    }

    fn flush(&mut self) -> Result<Vec<Yuv>> {
        guarded("VP9", || {
            self.decoder.flush();
            self.take()
        })
    }
}
