//! H.264 for a file made frame by frame (`scene_record`): RGBA pictures in, Annex B access units
//! out, on whatever encoder this host has (VideoToolbox on macOS, OpenH264 on Linux and Windows
//! with the `openh264` feature). The frames' times are the caller's: a take's clock, not the
//! wall's, so the same frames encode the same way however long each took to draw.

use std::time::Duration;

use crate::{AccessUnit, Error, Result};

/// Whether this build has an encoder [`RgbaEncoder`] can use.
pub fn available() -> bool {
    cfg!(target_os = "macos") || cfg!(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))
}

/// The bitrate for a take of `width` x `height` at `fps`: enough that screen content stays sharp,
/// about a fifth of a bit per pixel per frame, within 1 and 40 Mbit/s.
pub fn bitrate_for((width, height): (u32, u32), fps: u32) -> u32 {
    (u64::from(width) * u64::from(height) * u64::from(fps) / 5).clamp(1_000_000, 40_000_000) as u32
}

/// An encoder of RGBA pictures.
pub struct RgbaEncoder(imp::Inner);

impl RgbaEncoder {
    /// An encoder for pictures of `size` at `fps`, with a keyframe every `keyframe_every` frames at
    /// most. Both sides of `size` are even.
    pub fn new(size: (u32, u32), fps: u32, keyframe_every: u32) -> Result<RgbaEncoder> {
        if !size.0.is_multiple_of(2) || !size.1.is_multiple_of(2) {
            return Err(Error::InvalidInput(format!("a {}x{} picture has an odd side", size.0, size.1)));
        }
        let config = crate::EncoderConfig {
            fps,
            bitrate_bps: bitrate_for(size, fps),
            max_bitrate_bps: None,
            keyframe_interval: Duration::from_secs_f64(f64::from(keyframe_every.max(1)) / f64::from(fps.max(1))),
            max_size: None,
            deterministic: true,
            ..crate::EncoderConfig::default()
        };
        imp::Inner::new(config).map(RgbaEncoder)
    }

    /// Encodes one `width` x `height` RGBA picture shown at `pts` (an IDR when `keyframe`): the
    /// access units that came out, none when the encoder dropped it.
    pub fn encode(&mut self, rgba: &[u8], (width, height): (u32, u32), pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
        if rgba.len() != width as usize * height as usize * 4 {
            return Err(Error::InvalidInput(format!("{} bytes is not a {width}x{height} RGBA picture", rgba.len())));
        }
        self.0.encode(rgba, (width, height), pts, keyframe)
    }

    /// The SPS and PPS of the stream so far (NAL units without start codes), once a keyframe is out.
    pub fn parameter_sets(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        self.0.parameter_sets()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{AccessUnit, Duration, Error, Result};
    use crate::Encoder as _;
    use sim_coresim::videotoolbox::{PixelBufferPool, PixelFormat};

    pub struct Inner {
        encoder: crate::VtEncoder,
        pool: Option<PixelBufferPool>,
    }

    impl Inner {
        pub fn new(config: crate::EncoderConfig) -> Result<Inner> {
            Ok(Inner { encoder: crate::VtEncoder::new(config)?, pool: None })
        }

        pub fn encode(&mut self, rgba: &[u8], (width, height): (u32, u32), pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
            let to_err = |e: sim_coresim::Error| Error::Source(e.to_string());
            if self.pool.as_ref().is_none_or(|p| p.size() != (width, height)) {
                self.pool = Some(PixelBufferPool::new(width, height, PixelFormat::Rgba).map_err(to_err)?);
            }
            let pool = self.pool.as_ref().ok_or_else(|| Error::Source("no pool".into()))?;
            let buffer = pool.fill(rgba, width as usize * 4).map_err(to_err)?;
            self.encoder.encode(&buffer, pts, keyframe)
        }

        pub fn parameter_sets(&self) -> Option<(Vec<u8>, Vec<u8>)> {
            let sets = self.encoder.parameter_sets();
            sets.sps().zip(sets.pps()).map(|(a, b)| (a.to_vec(), b.to_vec()))
        }
    }
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
mod imp {
    use super::{AccessUnit, Duration, Result};
    use crate::Encoder as _;

    pub struct Inner(crate::OpenH264Encoder);

    impl Inner {
        pub fn new(config: crate::EncoderConfig) -> Result<Inner> {
            crate::OpenH264Encoder::new(config).map(Inner)
        }

        pub fn encode(&mut self, rgba: &[u8], (width, height): (u32, u32), pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
            let picture = crate::Picture::new(width, height, crate::PixelOrder::Rgba, rgba.to_vec());
            self.0.encode(&picture, pts, keyframe)
        }

        pub fn parameter_sets(&self) -> Option<(Vec<u8>, Vec<u8>)> {
            let sets = self.0.parameter_sets();
            sets.sps().zip(sets.pps()).map(|(a, b)| (a.to_vec(), b.to_vec()))
        }
    }
}

#[cfg(not(any(target_os = "macos", all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))))]
mod imp {
    use super::{AccessUnit, Duration, Error, Result};

    pub struct Inner;

    impl Inner {
        pub fn new(_: crate::EncoderConfig) -> Result<Inner> {
            Err(Error::Unsupported(
                "no H.264 encoder in this build (macOS has VideoToolbox; Linux and Windows need the `openh264` feature)".into(),
            ))
        }

        pub fn encode(&mut self, _: &[u8], _: (u32, u32), _: Duration, _: bool) -> Result<Vec<AccessUnit>> {
            Err(Error::Unsupported("no H.264 encoder in this build".into()))
        }

        pub fn parameter_sets(&self) -> Option<(Vec<u8>, Vec<u8>)> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_follows_the_picture_within_limits() {
        assert_eq!(bitrate_for((16, 16), 30), 1_000_000);
        assert_eq!(bitrate_for((1920, 1080), 30), 12_441_600);
        assert_eq!(bitrate_for((7680, 4320), 60), 40_000_000);
    }

    #[test]
    fn an_odd_picture_or_a_short_buffer_is_refused() {
        assert!(RgbaEncoder::new((15, 16), 30, 30).is_err());
        if let Ok(mut e) = RgbaEncoder::new((16, 16), 30, 30) {
            assert!(matches!(e.encode(&[0; 10], (16, 16), Duration::ZERO, true), Err(Error::InvalidInput(_))));
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    type ParameterSets = Option<(Vec<u8>, Vec<u8>)>;

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    /// A moving gradient with a hard edge: enough that the encoder splits work across slices.
    fn picture(n: u32, (w, h): (u32, u32)) -> Vec<u8> {
        (0..w * h).flat_map(|i| [((i % w + n * 7) % 256) as u8, ((i / w + n * 3) % 256) as u8, (i % 97) as u8, 255]).collect()
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    fn take(size: (u32, u32)) -> (Vec<Vec<u8>>, ParameterSets) {
        let mut e = RgbaEncoder::new(size, 30, 30).expect("encoder");
        let mut out = Vec::new();
        for n in 0..12 {
            let pts = Duration::from_millis(u64::from(n) * 1000 / 30);
            out.extend(e.encode(&picture(n, size), size, pts, n == 0).expect("encode").into_iter().map(|u| u.data));
        }
        (out, e.parameter_sets())
    }

    // OpenH264 only: VideoToolbox's bytes are its own.
    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    #[test]
    fn the_same_pictures_encode_to_the_same_bytes_and_parameter_sets() {
        let (a, b) = (take((1280, 800)), take((1280, 800)));
        assert!(a.1.is_some(), "a keyframe is out");
        assert_eq!(a.1, b.1, "parameter sets");
        assert!(a.0 == b.0, "access units");
    }
}
