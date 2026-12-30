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

/// The lowest and highest bitrate a take may ask for, bits per second: 100 kbit/s, and 240 Mbit/s,
/// H.264 level 5.2's ceiling (what OpenH264 takes).
pub const BITRATE_RANGE: std::ops::RangeInclusive<u32> = 100_000..=240_000_000;

/// What a take's file is coded as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// H.264 in an MP4 (8-bit 4:2:0): VideoToolbox or OpenH264, whichever the host has.
    H264,
    /// HEVC Main 10 in an MP4 (10-bit 4:2:0).
    Hevc10,
    /// Apple ProRes 4444 in a MOV (12-bit 4:4:4 with alpha).
    ProRes4444,
    /// Apple ProRes 4444 XQ in a MOV: the same format at the highest data rate.
    ProRes4444Xq,
}

impl Codec {
    /// The codec named `name` (`h264`, `hevc_main10`, `prores_4444` or `prores_4444_xq`).
    pub fn parse(name: &str) -> Result<Codec> {
        match name {
            "h264" => Ok(Codec::H264),
            "hevc_main10" => Ok(Codec::Hevc10),
            "prores_4444" => Ok(Codec::ProRes4444),
            "prores_4444_xq" => Ok(Codec::ProRes4444Xq),
            other => Err(Error::InvalidInput(format!("unknown codec \"{other}\"; it is h264, hevc_main10, prores_4444 or prores_4444_xq"))),
        }
    }

    /// The name [`Codec::parse`] reads.
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc10 => "hevc_main10",
            Codec::ProRes4444 => "prores_4444",
            Codec::ProRes4444Xq => "prores_4444_xq",
        }
    }

    /// The file extension of the container this codec goes in.
    pub fn extension(self) -> &'static str {
        match self {
            Codec::H264 | Codec::Hevc10 => "mp4",
            Codec::ProRes4444 | Codec::ProRes4444Xq => "mov",
        }
    }

    /// The ProRes quantizer and sample description this codec is written with, or none for the
    /// codecs that aren't ProRes.
    pub fn prores(self) -> Option<(crate::prores::Quality, crate::mov::Profile)> {
        match self {
            Codec::ProRes4444 => Some((crate::prores::Quality::P4444, crate::mov::Profile::P4444)),
            Codec::ProRes4444Xq => Some((crate::prores::Quality::XQ, crate::mov::Profile::Xq)),
            Codec::H264 | Codec::Hevc10 => None,
        }
    }

    /// Whether this build can write the codec, or what it lacks. ProRes is written in pure Rust
    /// ([`crate::prores`]) on every host; HEVC Main 10 needs a 10-bit encoder fed from the float
    /// scene target, which none here is.
    pub fn check(self) -> Result<()> {
        match self {
            Codec::H264 if available() => Ok(()),
            Codec::H264 => Err(Error::Unsupported(
                "no H.264 encoder in this build (macOS has VideoToolbox; Linux and Windows need the `openh264` feature)".into(),
            )),
            Codec::Hevc10 => Err(Error::Unsupported(hevc_missing(host_os()))),
            Codec::ProRes4444 | Codec::ProRes4444Xq => Ok(()),
        }
    }
}

fn host_os() -> &'static str {
    std::env::consts::OS
}

/// Why `os` (a [`std::env::consts::OS`] name) can't write HEVC Main 10, naming the encoder it
/// would take. Pure, so every host tests every message (#3658).
fn hevc_missing(os: &str) -> String {
    let (host, encoder) = match os {
        "macos" => ("this build", "VideoToolbox's HEVC Main 10 session is the planned one"),
        "windows" => ("Windows", "Media Foundation's HEVC encoder MFT is the planned one"),
        _ => ("this host", "VA-API or an ffmpeg handoff (libx265) is the planned one"),
    };
    format!(
        "HEVC Main 10 needs a 10-bit HEVC encoder, and {host} has none wired to the scene's float target ({encoder}; OpenH264 is H.264 only). \
         Use codec h264, prores_4444 or prores_4444_xq, which every host writes"
    )
}

/// How a take's bitrate is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Rate {
    /// [`bitrate_for`] the picture.
    #[default]
    Auto,
    /// An average, bits per second within [`BITRATE_RANGE`].
    Bitrate(u32),
    /// A constant quantizer, 0 (best) to [`crate::MAX_CRF`]: OpenH264 only.
    Crf(u8),
}

/// Whether this host's encoder can take `rate`: [`check_rate_on`] for this build, so a dry run
/// refuses what the real encode would.
pub fn check_rate(rate: Rate) -> Result<()> {
    check_rate_on(rate, cfg!(target_os = "macos"))
}

/// [`check_rate`] for an encoder that is VideoToolbox (`videotoolbox`) or OpenH264: the former
/// has no constant-quality mode. Pure, so every host can test both.
pub fn check_rate_on(rate: Rate, videotoolbox: bool) -> Result<()> {
    match rate {
        Rate::Bitrate(bps) if !BITRATE_RANGE.contains(&bps) => {
            Err(Error::InvalidInput(format!("a bitrate of {bps} bit/s is outside {} to {}", BITRATE_RANGE.start(), BITRATE_RANGE.end())))
        }
        Rate::Crf(q) if q > crate::MAX_CRF => Err(Error::InvalidInput(format!("crf {q} is outside 0 to {}", crate::MAX_CRF))),
        Rate::Crf(_) if videotoolbox => Err(Error::Unsupported(
            "VideoToolbox's H.264 has no constant-quality mode (OpenH264 on Linux and Windows has one): give `output.bitrate`".into(),
        )),
        _ => Ok(()),
    }
}

/// An encoder of RGBA pictures.
pub struct RgbaEncoder(imp::Inner);

impl RgbaEncoder {
    /// An encoder for pictures of `size` at `fps`, with a keyframe every `keyframe_every` frames at
    /// most. Both sides of `size` are even.
    pub fn new(size: (u32, u32), fps: u32, keyframe_every: u32) -> Result<RgbaEncoder> {
        RgbaEncoder::with_rate(size, fps, keyframe_every, Rate::Auto)
    }

    /// [`RgbaEncoder::new`] at `rate`.
    pub fn with_rate(size: (u32, u32), fps: u32, keyframe_every: u32, rate: Rate) -> Result<RgbaEncoder> {
        check_rate(rate)?;
        if !size.0.is_multiple_of(2) || !size.1.is_multiple_of(2) {
            return Err(Error::InvalidInput(format!("a {}x{} picture has an odd side", size.0, size.1)));
        }
        let config = crate::EncoderConfig {
            fps,
            bitrate_bps: match rate {
                Rate::Bitrate(bps) => bps,
                Rate::Auto | Rate::Crf(_) => bitrate_for(size, fps),
            },
            crf: if let Rate::Crf(q) = rate { Some(q) } else { None },
            max_bitrate_bps: None,
            keyframe_interval: Duration::from_secs_f64(f64::from(keyframe_every.max(1)) / f64::from(fps.max(1))),
            max_size: None,
            deterministic: true,
            // A file made frame by frame keeps every frame, whatever the rate: a dropped one is a hole in the take.
            skip_frames: false,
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
    fn crf_is_refused_where_the_encoder_has_no_quality_mode_and_only_there() {
        let e = check_rate_on(Rate::Crf(20), true).expect_err("videotoolbox");
        assert!(matches!(e, Error::Unsupported(_)) && e.to_string().contains("output.bitrate"), "{e}");
        check_rate_on(Rate::Crf(20), false).expect("openh264");
        for videotoolbox in [true, false] {
            check_rate_on(Rate::Auto, videotoolbox).expect("auto");
            check_rate_on(Rate::Bitrate(2_000_000), videotoolbox).expect("bitrate");
            assert!(check_rate_on(Rate::Bitrate(1), videotoolbox).is_err());
            assert!(check_rate_on(Rate::Crf(crate::MAX_CRF + 1), videotoolbox).is_err());
        }
        assert_eq!(check_rate(Rate::Crf(20)).is_err(), cfg!(target_os = "macos"));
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

    #[test]
    fn hevc_refusal_names_each_hosts_missing_encoder() {
        assert!(hevc_missing("windows").contains("Media Foundation"));
        assert!(hevc_missing("linux").contains("VA-API") && hevc_missing("linux").contains("libx265"));
        assert!(hevc_missing("macos").contains("VideoToolbox"));
        for os in ["windows", "linux", "macos"] {
            assert!(hevc_missing(os).contains("prores_4444"), "{os} names what it can write");
        }
    }

    #[test]
    fn codecs_parse_by_name_and_hevc_says_what_this_host_lacks() {
        for c in [Codec::H264, Codec::Hevc10, Codec::ProRes4444, Codec::ProRes4444Xq] {
            assert_eq!(Codec::parse(c.name()).expect("round trip"), c);
        }
        assert_eq!((Codec::H264.extension(), Codec::Hevc10.extension()), ("mp4", "mp4"));
        assert_eq!((Codec::ProRes4444.extension(), Codec::ProRes4444Xq.extension()), ("mov", "mov"));
        assert!(matches!(Codec::parse("av1"), Err(Error::InvalidInput(m)) if m.contains("prores_4444_xq")));
        let hevc = Codec::Hevc10.check().expect_err("no HEVC Main 10 encoder");
        assert!(matches!(&hevc, Error::Unsupported(m) if m.contains("HEVC Main 10") && m.contains("10-bit")), "{hevc}");
        // ProRes is written in Rust, so every host can.
        for prores in [Codec::ProRes4444, Codec::ProRes4444Xq] {
            prores.check().expect("ProRes is written everywhere");
            assert!(prores.prores().is_some());
        }
        assert!(Codec::H264.prores().is_none() && Codec::Hevc10.prores().is_none());
        assert_eq!(Codec::H264.check().is_ok(), available());
    }

    #[test]
    fn a_rate_outside_its_limits_is_refused_before_an_encoder_is_asked() {
        for bad in [Rate::Bitrate(99_999), Rate::Bitrate(240_000_001), Rate::Crf(52)] {
            assert!(matches!(RgbaEncoder::with_rate((16, 16), 30, 30, bad), Err(Error::InvalidInput(_))), "{bad:?}");
        }
        // Where an encoder is built the rest is up to it; where none is, it says so rather than panicking.
        let ok = RgbaEncoder::with_rate((16, 16), 30, 30, Rate::Bitrate(100_000));
        assert_eq!(ok.is_ok(), available());
        if !available() {
            assert!(matches!(ok, Err(Error::Unsupported(_))));
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    fn frames_at(rate: Rate) -> usize {
        let size = (320, 240);
        let mut e = RgbaEncoder::with_rate(size, 30, 30, rate).expect("encoder");
        (0..30)
            .map(|n| {
                let pts = Duration::from_millis(u64::from(n) * 1000 / 30);
                e.encode(&picture(n, size), size, pts, n == 0).expect("encode").len()
            })
            .sum()
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    #[test]
    fn a_take_keeps_every_frame_at_any_rate() {
        // A busy picture at 100 kbit/s, and a crf of 0, are where a rate control skips frames.
        for rate in [Rate::Crf(0), Rate::Crf(30), Rate::Bitrate(100_000), Rate::Auto] {
            assert_eq!(frames_at(rate), 30, "{rate:?}");
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    fn bytes_at(rate: Rate) -> usize {
        let size = (320, 240);
        let mut e = RgbaEncoder::with_rate(size, 30, 30, rate).expect("encoder");
        (0..12)
            .map(|n| {
                let pts = Duration::from_millis(u64::from(n) * 1000 / 30);
                e.encode(&picture(n, size), size, pts, n == 0).expect("encode").iter().map(|u| u.data.len()).sum::<usize>()
            })
            .sum()
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    #[test]
    fn a_lower_crf_and_a_higher_bitrate_both_make_a_larger_file() {
        assert!(bytes_at(Rate::Crf(10)) > bytes_at(Rate::Crf(40)), "crf 10 keeps more than crf 40");
        assert!(bytes_at(Rate::Bitrate(20_000_000)) > bytes_at(Rate::Bitrate(200_000)), "20 Mbit/s keeps more than 200 kbit/s");
    }
}
