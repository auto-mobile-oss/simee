//! AV1 for `video:` files on Linux: `re_rav1d`, a Rust port of dav1d (the `av1` feature), behind
//! the [`VideoDecoder`] trait the movie decoder feeds. One thread and a frame delay of one, so
//! the picture of each temporal unit comes out as the unit is fed.

use re_rav1d::{Decoder, Error as Dav1dError, Picture, PixelLayout, PlanarImageComponent, Settings};

use crate::decoder::{Planes, Samples, VideoDecoder, Yuv, guarded};
use crate::error::{Error, Result};

/// `re_rav1d` as a [`VideoDecoder`].
pub(crate) struct Av1 {
    decoder: Decoder,
}

impl Av1 {
    pub(crate) fn new() -> Result<Av1> {
        Ok(Av1 { decoder: new_decoder()? })
    }

    /// The pictures the decoder has ready.
    fn take(&mut self, out: &mut Vec<Yuv>) -> Result<()> {
        loop {
            match self.decoder.get_picture() {
                Ok(picture) => out.push(copy_out(&picture)?),
                Err(Dav1dError::Again) => return Ok(()),
                Err(e) => return Err(failed("a frame doesn't decode", e)),
            }
        }
    }
}

fn new_decoder() -> Result<Decoder> {
    let mut settings = Settings::new();
    settings.set_n_threads(1);
    settings.set_max_frame_delay(1);
    Decoder::with_settings(&settings).map_err(|e| failed("can't start", e))
}

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Capture(format!("the AV1 decoder: {what}: {e}"))
}

/// A decoded picture as tight 8-bit I420. Planes deeper than 8 bits hold a native-endian `u16`
/// a sample (little-endian on every host this builds for).
fn copy_out(picture: &Picture) -> Result<Yuv> {
    let subsampling = match picture.pixel_layout() {
        PixelLayout::I420 => (1, 1),
        PixelLayout::I422 => (1, 0),
        PixelLayout::I444 => (0, 0),
        PixelLayout::I400 => return Err(failed("a picture isn't one this host shows", "monochrome")),
    };
    let depth = picture.bits_per_component().and_then(|b| u32::try_from(b.0).ok()).unwrap_or(8);
    let wide = picture.bit_depth() > 8;
    let planes =
        [PlanarImageComponent::Y, PlanarImageComponent::U, PlanarImageComponent::V].map(|c| (picture.plane(c), picture.stride(c) as usize));
    let plane = |i: usize| -> (Samples<'_>, usize) {
        let (data, stride) = &planes[i];
        if wide { (Samples::WideLe(data.as_ref()), stride / 2) } else { (Samples::Bytes(data.as_ref()), *stride) }
    };
    Planes {
        width: picture.width() as usize,
        height: picture.height() as usize,
        planes: [plane(0), plane(1), plane(2)],
        depth,
        subsampling,
    }
    .to_i420()
    .ok_or_else(|| failed("a picture isn't one this host shows", format!("{}x{}, {depth} bits", picture.width(), picture.height())))
}

impl VideoDecoder for Av1 {
    fn reset(&mut self) -> Result<()> {
        self.decoder = new_decoder()?;
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<Yuv>> {
        guarded("AV1", || {
            let mut out = Vec::new();
            let mut sent = self.decoder.send_data(unit.to_vec(), None, None, None);
            // `Again` from sending: pictures have to be taken before the rest of the unit goes in.
            while let Err(Dav1dError::Again) = sent {
                self.take(&mut out)?;
                sent = self.decoder.send_pending_data();
            }
            sent.map_err(|e| failed("a frame doesn't decode", e))?;
            self.take(&mut out)?;
            Ok(out)
        })
    }

    fn flush(&mut self) -> Result<Vec<Yuv>> {
        guarded("AV1", || {
            let mut out = Vec::new();
            self.take(&mut out)?;
            Ok(out)
        })
    }
}
