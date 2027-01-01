//! VideoToolbox: [`VtEncoder`] (a real-time `VTCompressionSession` per input size) and
//! [`Decoder`] (a persistent `VTDecompressionSession`: H.264 access units or VP9 frames in decode
//! order, IOSurface-backed BGRA pictures out; the recordings player's decoder, #1055, and the
//! check that the encoder's output decodes).

use std::time::{Duration, Instant};

use sim_core::color::Color;
use sim_coresim::videotoolbox::{self as vt, CompressionSession, DecompressionSession, H264Config, H264Profile, PixelBuffer};

use crate::annexb::{self, NAL_PPS, NAL_SPS, ParameterSets};
use crate::config::{EncoderConfig, Hardware, Profile, output_size};
use crate::stream::{AccessUnit, Encoder};
use crate::{Error, Result};

fn coresim(e: sim_coresim::Error) -> Error {
    match e {
        sim_coresim::Error::Unavailable(m) | sim_coresim::Error::Unsupported(m) | sim_coresim::Error::Setup(m) => Error::Unsupported(m),
        sim_coresim::Error::Invalid(m) => Error::InvalidInput(m),
        other => Error::Encoder(other.to_string()),
    }
}

struct Session {
    session: CompressionSession,
    input: (u32, u32),
    output: (u32, u32),
}

/// H.264 on VideoToolbox, real time, no frame reordering (so every picture comes out before the
/// next goes in), at most [`EncoderConfig::keyframe_frames`] frames between IDRs. The session is
/// made for the first picture's size and made again when the size changes (a rotation); a picture
/// larger than [`EncoderConfig::max_size`] is scaled down by VideoToolbox on the way in.
pub struct VtEncoder {
    config: EncoderConfig,
    bitrate: u32,
    session: Option<Session>,
    sets: ParameterSets,
    sessions: u64,
}

impl VtEncoder {
    pub fn new(config: EncoderConfig) -> Result<VtEncoder> {
        config.validate()?;
        let bitrate = config.clamp_bitrate(u64::from(config.bitrate_bps));
        Ok(VtEncoder { config, bitrate, session: None, sets: ParameterSets::default(), sessions: 0 })
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Whether the current session runs on the hardware encoder; `None` before the first picture.
    /// With [`Hardware::Prefer`], `Some(false)` means VideoToolbox fell back to software.
    pub fn hardware(&self) -> Option<bool> {
        self.session.as_ref().map(|s| s.session.hardware())
    }

    /// The size pictures come out at; `None` before the first.
    pub fn output_size(&self) -> Option<(u32, u32)> {
        self.session.as_ref().map(|s| s.output)
    }

    /// The SPS and PPS of the stream so far.
    pub fn parameter_sets(&self) -> &ParameterSets {
        &self.sets
    }

    /// Sessions made so far (more than one after a size change).
    pub fn sessions(&self) -> u64 {
        self.sessions
    }

    fn h264_config(&self, (width, height): (u32, u32)) -> H264Config {
        let max_bytes = self.config.max_bitrate_bps.map(|bps| u64::from(bps) / 8);
        H264Config {
            width,
            height,
            profile: match self.config.profile {
                Profile::ConstrainedBaseline => H264Profile::ConstrainedBaseline,
                Profile::Main => H264Profile::Main,
            },
            hardware: match self.config.hardware {
                Hardware::Require => vt::Hardware::Require,
                Hardware::Prefer => vt::Hardware::Prefer,
                Hardware::Software => vt::Hardware::Avoid,
            },
            real_time: true,
            max_keyframe_interval: self.config.keyframe_frames(),
            max_keyframe_interval_duration: Some(self.config.keyframe_interval),
            average_bitrate: self.bitrate,
            data_rate_limits: max_bytes.map(|b| vec![(b, 1.0)]).unwrap_or_default(),
            expected_fps: f64::from(self.config.fps),
            color: Color::SCREEN,
        }
    }

    fn session_for(&mut self, input: (u32, u32)) -> Result<&mut Session> {
        if self.session.as_ref().is_none_or(|s| s.input != input) {
            self.session = None;
            let output = output_size(input, self.config.max_size);
            let session = CompressionSession::new(&self.h264_config(output)).map_err(coresim)?;
            self.sessions += 1;
            self.session = Some(Session { session, input, output });
        }
        self.session.as_mut().ok_or_else(|| Error::Encoder("no session".into()))
    }
}

impl Encoder<PixelBuffer> for VtEncoder {
    fn encode(&mut self, picture: &PixelBuffer, pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
        let session = self.session_for(picture.size())?;
        let start = Instant::now();
        session.session.encode(picture, pts, keyframe).map_err(coresim)?;
        let samples = session.session.complete(Some(pts)).map_err(coresim)?;
        let encode_time = start.elapsed();
        let mut out = Vec::with_capacity(samples.len());
        for sample in samples.into_iter().filter(|s| !s.dropped) {
            if sample.keyframe {
                self.sets.update(&sample.parameter_sets);
            }
            let data = self.sets.access_unit(&sample.data, sample.nal_length_size, sample.keyframe)?;
            out.push(AccessUnit { data, pts: sample.pts, keyframe: sample.keyframe, heartbeat: false, encode_time });
        }
        Ok(out)
    }

    fn set_bitrate(&mut self, bps: u64) -> Result<()> {
        self.bitrate = self.config.clamp_bitrate(bps);
        if let Some(s) = &self.session {
            s.session.set_bitrate(self.bitrate, &[]).map_err(coresim)?;
        }
        Ok(())
    }
}

/// Whether VideoToolbox decodes VP9 on this host (its supplemental decoder registered once per
/// process): [`Decoder::vp9`] needs it. Where it doesn't, VP9 needs another decoder (ffmpeg).
pub fn vp9_available() -> bool {
    vt::vp9_support().decodes
}

/// How VP9 decoding stands on this host, for a report: the registration call, the hardware
/// answer before and after it, and whether a session opens.
pub fn vp9_support() -> vt::Vp9Support {
    vt::vp9_support()
}

/// The `vpcC` record for a VP9 stream whose first frame is `frame`, from its uncompressed header:
/// the profile, and for a keyframe the bit depth (profiles 2 and 3 say 10 or 12) and the chroma
/// subsampling (profiles 1 and 3 say 4:2:2, 4:4:0 or 4:4:4; 0 and 2 are 4:2:0). Level 3.1,
/// limited range BT.709. A header that is cut short or isn't a keyframe's gives the profile's
/// usual format: 8-bit for profiles 0 and 1, 10-bit for 2 and 3, 4:2:0.
pub(crate) fn vpcc(frame: &[u8]) -> [u8; 12] {
    let mut record = vt::VPCC_DEFAULT;
    if let Some(&b) = frame.first()
        && b >> 6 == 0b10
    {
        let profile = (b >> 5 & 1) | (b >> 4 & 1) << 1;
        record[4] = profile;
        let (depth, chroma) = keyframe_format(frame, profile).unwrap_or((if profile >= 2 { 10 } else { 8 }, 0));
        record[6] = depth << 4 | chroma << 1;
    }
    record
}

/// A keyframe's bit depth and `vpcC` chroma subsampling code (0: 4:2:0, 2: 4:2:2, 3: 4:4:4), from
/// `color_config`; `None` when the frame isn't a keyframe, ends inside the header, or is 4:4:0
/// (which has no code in the record, so the profile's usual format is used).
fn keyframe_format(frame: &[u8], profile: u8) -> Option<(u8, u8)> {
    let mut bits = Bits { data: frame, pos: 4 };
    if profile == 3 {
        bits.take(1)?; // reserved_zero
    }
    if bits.take(1)? == 1 {
        return None; // show_existing_frame
    }
    if bits.take(1)? != 0 {
        return None; // not a keyframe
    }
    bits.take(2)?; // show_frame, error_resilient_mode
    if bits.take(24)? != 0x49_83_42 {
        return None; // frame_sync_code
    }
    let depth = if profile >= 2 { if bits.take(1)? == 1 { 12u8 } else { 10 } } else { 8 };
    let color_space = bits.take(3)?;
    let (sub_x, sub_y) = if color_space != 7 {
        bits.take(1)?; // color_range
        if profile & 1 == 1 { (bits.take(1)?, bits.take(1)?) } else { (1, 1) }
    } else if profile & 1 == 1 {
        (0, 0) // RGB: 4:4:4
    } else {
        return None; // RGB isn't allowed in profiles 0 and 2
    };
    let chroma = match (sub_x, sub_y) {
        (1, 1) => 0,
        (1, 0) => 2,
        (0, 0) => 3,
        _ => return None, // 4:4:0
    };
    Some((depth, chroma))
}

/// MSB-first reads over a byte slice.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            v = v << 1 | (byte >> (7 - self.pos % 8) & 1) as u32;
            self.pos += 1;
        }
        Some(v)
    }
}

/// What a [`Decoder`] decodes.
enum Stream {
    /// Annex B access units; each IDR's SPS and PPS (re)make the session.
    H264(Option<(DecompressionSession, Vec<u8>, Vec<u8>)>),
    /// VP9 frames of one size; the session opens on the first frame (its profile).
    Vp9 { width: u32, height: u32, color: Color, session: Option<DecompressionSession> },
}

/// Decodes with VideoToolbox on one persistent session, units in decode order: H.264 Annex B
/// access units ([`Decoder::new`]) or VP9 frames ([`Decoder::vp9`]). [`Decoder::decode_picture`]
/// hands back each picture asked for as an IOSurface-backed BGRA [`PixelBuffer`];
/// [`Decoder::decode`] only its size (the encoder's check).
pub struct Decoder {
    stream: Stream,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder::new()
    }
}

impl Decoder {
    /// An H.264 decoder: the first access unit must carry an SPS and a PPS.
    pub fn new() -> Decoder {
        Decoder { stream: Stream::H264(None) }
    }

    /// A VP9 decoder for frames of `width` x `height` and these colors; [`Error::Unsupported`] when VideoToolbox
    /// has no VP9 decoder here ([`vp9_available`]).
    pub fn vp9(width: u32, height: u32, color: Color) -> Result<Decoder> {
        if !vp9_available() {
            return Err(Error::Unsupported("VideoToolbox has no VP9 decoder on this host".into()));
        }
        Ok(Decoder { stream: Stream::Vp9 { width, height, color, session: None } })
    }

    /// The decoded picture's size.
    pub fn decode(&mut self, unit: &[u8]) -> Result<(u32, u32)> {
        let picture = self.decode_picture(unit, true)?.ok_or_else(|| Error::Encoder("no picture came out".into()))?;
        Ok(picture.size())
    }

    /// Decodes one unit (an Annex B access unit, a VP9 frame). With `show` its picture comes
    /// back; without, the unit is decoded for the ones after it and no picture is made.
    pub fn decode_picture(&mut self, unit: &[u8], show: bool) -> Result<Option<PixelBuffer>> {
        match &mut self.stream {
            Stream::H264(state) => {
                let units = annexb::annex_b_units(unit);
                let sps = units.iter().find(|n| annexb::nal_type(n) == NAL_SPS);
                let pps = units.iter().find(|n| annexb::nal_type(n) == NAL_PPS);
                if let (Some(sps), Some(pps)) = (sps, pps)
                    && state.as_ref().is_none_or(|(_, s, p)| s != sps || p != pps)
                {
                    let session = DecompressionSession::h264(&[sps, pps], 4).map_err(coresim)?;
                    *state = Some((session, sps.to_vec(), pps.to_vec()));
                }
                let (session, _, _) = state.as_mut().ok_or_else(|| Error::InvalidInput("no SPS and PPS before this access unit".into()))?;
                session.decode(&annexb::annex_b_to_length_prefixed(unit), show).map_err(coresim)
            }
            Stream::Vp9 { width, height, color, session } => {
                if session.is_none() {
                    *session = Some(DecompressionSession::vp9(*width, *height, &vpcc(unit), *color).map_err(coresim)?);
                }
                let session = session.as_mut().ok_or_else(|| Error::Encoder("no session".into()))?;
                session.decode(unit, show).map_err(coresim)
            }
        }
    }

    /// Whether the current session runs on the hardware decoder; `None` before the first unit.
    pub fn hardware(&self) -> Option<bool> {
        match &self.stream {
            Stream::H264(state) => state.as_ref().map(|(s, _, _)| s.hardware()),
            Stream::Vp9 { session, .. } => session.as_ref().map(DecompressionSession::hardware),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vpcc_record_follows_the_first_frames_profile() {
        // frame_marker 0b10, profile 0: a keyframe's first byte from libvpx.
        assert_eq!(vpcc(&[0x82, 0x49]), vt::VPCC_DEFAULT);
        let p1 = vpcc(&[0b1010_0000]);
        assert_eq!((p1[4], p1[6]), (1, 0x80));
        let p2 = vpcc(&[0b1001_0000]);
        assert_eq!((p2[4], p2[6]), (2, 0xa0));
        assert_eq!(vpcc(&[]), vt::VPCC_DEFAULT, "nothing to read");
        assert_eq!(vpcc(&[0x40]), vt::VPCC_DEFAULT, "no frame marker");
    }

    /// A keyframe header's bits, packed: profile, then (for 2 and 3) twelve-bit, color space,
    /// subsampling (for 1 and 3).
    fn keyframe(profile: u8, twelve: bool, color_space: u8, sub: (u8, u8)) -> Vec<u8> {
        let mut bits: Vec<u8> = vec![1, 0, profile & 1, profile >> 1];
        if profile == 3 {
            bits.push(0);
        }
        bits.extend([0, 0, 1, 0]); // show_existing_frame 0, key, show_frame 1, error_resilient 0
        for i in (0..24).rev() {
            bits.push((0x49_83_42u32 >> i & 1) as u8);
        }
        if profile >= 2 {
            bits.push(twelve as u8);
        }
        bits.extend((0..3).rev().map(|i| color_space >> i & 1));
        if color_space != 7 {
            bits.push(0); // limited range
        }
        if profile & 1 == 1 {
            if color_space != 7 {
                bits.extend([sub.0, sub.1]);
            }
            bits.push(0); // reserved_zero
        }
        bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, &x)| b | x << (7 - i))).collect()
    }

    #[test]
    fn the_vpcc_record_reads_depth_and_chroma_from_the_keyframe_header() {
        // (profile, twelve-bit, color space, subsampling) -> (profile, depth, chroma code)
        let cases = [
            ((0, false, 2, (1, 1)), (0, 8, 0)),
            ((1, false, 2, (1, 0)), (1, 8, 2)),
            ((1, false, 2, (0, 0)), (1, 8, 3)),
            ((1, false, 7, (0, 0)), (1, 8, 3)),
            ((2, false, 2, (1, 1)), (2, 10, 0)),
            ((2, true, 2, (1, 1)), (2, 12, 0)),
            ((3, false, 2, (0, 0)), (3, 10, 3)),
            ((3, true, 2, (1, 0)), (3, 12, 2)),
            ((3, true, 7, (0, 0)), (3, 12, 3)),
        ];
        for ((profile, twelve, cs, sub), (want_profile, depth, chroma)) in cases {
            let r = vpcc(&keyframe(profile, twelve, cs, sub));
            assert_eq!((r[4], r[6]), (want_profile, depth << 4 | chroma << 1), "profile {profile} {twelve} {cs} {sub:?}");
        }
    }

    #[test]
    fn a_non_keyframe_or_cut_header_falls_back_to_the_profiles_usual_format() {
        let mut inter = keyframe(3, true, 2, (1, 0));
        inter[0] |= 0b10; // frame_type = 1: bit 6 (marker, two profile bits, reserved, show_existing)
        let r = vpcc(&inter);
        assert_eq!((r[4], r[6]), (3, 0xa0));
        let cut = &keyframe(1, false, 2, (1, 0))[..2];
        let r = vpcc(cut);
        assert_eq!((r[4], r[6]), (1, 0x80));
        // 4:4:0 has no vpcC code: the profile's usual format, not 4:4:4.
        let r = vpcc(&keyframe(1, false, 2, (0, 1)));
        assert_eq!((r[4], r[6]), (1, 0x80));
    }
}
