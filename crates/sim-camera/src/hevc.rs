//! HEVC for `video:` files on Linux: `rust_h265`, a pure-Rust decoder (the `hevc` feature),
//! behind the [`VideoDecoder`] trait the movie decoder feeds.
//!
//! The decoder finishes a picture when the next one starts (or at an access unit delimiter), so
//! each access unit is followed by a delimiter: its picture is done when its unit is fed, as the
//! movie decoder's timing of a stream without B-frames expects.

use rust_h265::{Decoder, Frame, PixelData, parse_annex_b, parse_nal};

use crate::decoder::{Planes, Samples, VideoDecoder, Yuv, guarded};
use crate::error::{Error, Result};

/// An access unit delimiter: NAL unit type 35, layer 0, temporal id 0, then `pic_type` 2 (any
/// slice type) and the stop bit.
const DELIMITER: [u8; 3] = [0x46, 0x01, 0x50];

/// `rust_h265` as a [`VideoDecoder`].
pub(crate) struct Hevc {
    decoder: Decoder,
}

impl Hevc {
    pub(crate) fn new() -> Hevc {
        Hevc { decoder: new_decoder() }
    }
}

/// A decoder that hands pictures out in display order, as the movie decoder expects.
fn new_decoder() -> Decoder {
    Decoder::new().with_display_order()
}

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Capture(format!("the HEVC decoder: {what}: {e}"))
}

fn samples(p: &PixelData) -> Samples<'_> {
    match p {
        PixelData::U8(b) => Samples::Bytes(b),
        PixelData::U16(s) => Samples::Wide(s),
    }
}

/// A decoded picture as tight 8-bit I420.
fn copy_out(frame: &Frame) -> Option<Yuv> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    // 4:2:0 halves the chroma planes both ways, 4:2:2 across only, 4:4:4 neither.
    let subsampling = match frame.chroma_format_idc {
        1 => (1, 1),
        2 => (1, 0),
        3 => (0, 0),
        _ => return None,
    };
    let chroma_w = if subsampling.0 == 1 { w.div_ceil(2) } else { w };
    Planes {
        width: w,
        height: h,
        planes: [(samples(&frame.y), w), (samples(&frame.u), chroma_w), (samples(&frame.v), chroma_w)],
        depth: u32::from(frame.bit_depth),
        subsampling,
    }
    .to_i420()
}

impl Hevc {
    fn take(&mut self, out: &mut Vec<Yuv>, next: impl Fn(&mut Decoder) -> Option<Frame>) -> Result<()> {
        while let Some(frame) = next(&mut self.decoder) {
            out.push(copy_out(&frame).ok_or_else(|| {
                failed(
                    "a picture isn't one this host shows",
                    format!("{}x{}, chroma format {}, {} bits", frame.width, frame.height, frame.chroma_format_idc, frame.bit_depth),
                )
            })?);
        }
        Ok(())
    }
}

impl VideoDecoder for Hevc {
    fn reset(&mut self) -> Result<()> {
        self.decoder = new_decoder();
        Ok(())
    }

    fn decode(&mut self, annexb: &[u8]) -> Result<Vec<Yuv>> {
        guarded("HEVC", || {
            let mut out = Vec::new();
            let delimiter = parse_nal(&DELIMITER).ok_or_else(|| failed("the access unit delimiter", "doesn't parse"))?;
            for nal in parse_annex_b(annexb).iter().chain([&delimiter]) {
                self.decoder.decode_nal(nal).map_err(|e| failed("a frame doesn't decode", e))?;
                self.take(&mut out, Decoder::next_output)?;
            }
            Ok(out)
        })
    }

    fn flush(&mut self) -> Result<Vec<Yuv>> {
        guarded("HEVC", || {
            let mut out = Vec::new();
            self.take(&mut out, Decoder::flush)?;
            Ok(out)
        })
    }
}
