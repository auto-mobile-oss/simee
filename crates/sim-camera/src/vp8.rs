//! VP8 for an app on host ART ([`crate::codec`]): `vp8-decoder`, a pure-Rust decoder (the `vp8` feature), behind the
//! [`VideoDecoder`] trait. A unit is one frame, shown at once or never (a reference for later ones).

use vp8_decoder::Decoder;

use crate::decoder::{Planes, Samples, VideoDecoder, Yuv, guarded};
use crate::error::{Error, Result};

/// `vp8-decoder` as a [`VideoDecoder`]. It takes no picture larger than 4096 x 2304 has pixels.
pub(crate) struct Vp8(Decoder);

impl Vp8 {
    pub(crate) fn new() -> Vp8 {
        Vp8(Decoder::new())
    }
}

impl VideoDecoder for Vp8 {
    fn reset(&mut self) -> Result<()> {
        self.0 = Decoder::new();
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<Yuv>> {
        guarded("VP8", || {
            let shown = self.0.decode(unit).map_err(|e| Error::Capture(format!("the VP8 decoder: a frame doesn't decode: {e}")))?;
            let Some(p) = shown else { return Ok(Vec::new()) };
            let planes = Planes {
                width: p.width as usize,
                height: p.height as usize,
                planes: [(Samples::Bytes(p.y), p.y_stride), (Samples::Bytes(p.u), p.uv_stride), (Samples::Bytes(p.v), p.uv_stride)],
                depth: 8,
                subsampling: (1, 1),
            };
            let picture = planes.to_i420();
            picture
                .map(|y| vec![y])
                .ok_or_else(|| Error::Capture(format!("the VP8 decoder: a picture of {}x{} isn't one this host shows", p.width, p.height)))
        })
    }

    fn flush(&mut self) -> Result<Vec<Yuv>> {
        Ok(Vec::new())
    }

    fn drops_pictures(&self) -> bool {
        true
    }
}
