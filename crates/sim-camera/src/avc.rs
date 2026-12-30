//! H.264 for `video:` files on Linux: Cisco's OpenH264 decoder (built from source behind the
//! `openh264` feature), behind the [`VideoDecoder`] trait the movie decoder feeds, so the movie decoder's
//! frame ordering is tested with a fake and this wrapper with a real stream.

use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;

use crate::decoder::{VideoDecoder, Yuv};
use crate::error::{Error, Result};

/// OpenH264 as a [`VideoDecoder`].
pub(crate) struct OpenH264 {
    decoder: Decoder,
}

impl OpenH264 {
    pub(crate) fn new() -> Result<OpenH264> {
        Ok(OpenH264 { decoder: new_decoder()? })
    }
}

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Capture(format!("the H.264 decoder: {what}: {e}"))
}

/// A decoder that doesn't flush a picture after each packet: with B-frames it buffers and
/// releases pictures in display order, and flushing early would release them out of it.
fn new_decoder() -> Result<Decoder> {
    let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    Decoder::with_api_config(OpenH264API::from_source(), config).map_err(|e| failed("can't start", e))
}

/// A decoded picture's planes copied into one tight I420 buffer, an odd side cropped by one.
fn copy_out(yuv: &impl YUVSource) -> Option<Yuv> {
    let (w, h) = yuv.dimensions();
    let (w, h) = (w & !1, h & !1);
    if w == 0 || h == 0 {
        return None;
    }
    let (ys, us, _) = yuv.strides();
    let mut data = Vec::with_capacity(w * h * 3 / 2);
    for row in 0..h {
        data.extend_from_slice(yuv.y().get(row * ys..row * ys + w)?);
    }
    for plane in [yuv.u(), yuv.v()] {
        for row in 0..h / 2 {
            data.extend_from_slice(plane.get(row * us..row * us + w / 2)?);
        }
    }
    Some(Yuv { width: w as u32, height: h as u32, data })
}

impl VideoDecoder for OpenH264 {
    fn reset(&mut self) -> Result<()> {
        self.decoder = new_decoder()?;
        Ok(())
    }

    fn decode(&mut self, annexb: &[u8]) -> Result<Vec<Yuv>> {
        let out = self.decoder.decode(annexb).map_err(|e| failed("a frame doesn't decode", e))?;
        Ok(out.as_ref().and_then(copy_out).into_iter().collect())
    }

    fn flush(&mut self) -> Result<Vec<Yuv>> {
        let frames = self.decoder.flush_remaining().map_err(|e| failed("flushing", e))?;
        Ok(frames.iter().filter_map(copy_out).collect())
    }

    fn drops_pictures(&self) -> bool {
        true
    }
}
