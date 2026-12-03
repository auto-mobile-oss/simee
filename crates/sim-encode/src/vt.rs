//! VideoToolbox: [`VtEncoder`] (a real-time `VTCompressionSession` per input size) and
//! [`Decoder`] (a persistent `VTDecompressionSession`: H.264 access units or VP9 frames in decode
//! order, IOSurface-backed BGRA pictures out; the recordings player's decoder, #1055, and the
//! check that the encoder's output decodes).

use std::time::{Duration, Instant};

use sim_coresim::videotoolbox::{self as vt, CompressionSession, DecompressionSession, H264Config, H264Profile, PixelBuffer};

use crate::annexb::{self, NAL_PPS, NAL_SPS, ParameterSets};
use crate::config::{EncoderConfig, Hardware, Profile, output_size};
use crate::stream::{AccessUnit, Encoder};
use crate::{Error, Result};

fn coresim(e: sim_coresim::Error) -> Error {
    match e {
        sim_coresim::Error::Unavailable(m) => Error::Unsupported(m),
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

/// The `vpcC` record for a VP9 stream whose first frame is `frame`: its profile from the frame's
/// uncompressed header (`frame_marker`, then the profile's low and high bits), 8-bit for
/// profiles 0 and 1 and 10-bit for 2 and 3, 4:2:0, level 3.1, limited range BT.709.
pub(crate) fn vpcc(frame: &[u8]) -> [u8; 12] {
    let mut record = vt::VPCC_DEFAULT;
    if let Some(&b) = frame.first()
        && b >> 6 == 0b10
    {
        let profile = (b >> 5 & 1) | (b >> 4 & 1) << 1;
        record[4] = profile;
        record[6] = if profile >= 2 { 0xa0 } else { 0x80 };
    }
    record
}

/// What a [`Decoder`] decodes.
enum Stream {
    /// Annex B access units; each IDR's SPS and PPS (re)make the session.
    H264(Option<(DecompressionSession, Vec<u8>, Vec<u8>)>),
    /// VP9 frames of one size; the session opens on the first frame (its profile).
    Vp9 { width: u32, height: u32, session: Option<DecompressionSession> },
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

    /// A VP9 decoder for frames of `width` x `height`; [`Error::Unsupported`] when VideoToolbox
    /// has no VP9 decoder here ([`vp9_available`]).
    pub fn vp9(width: u32, height: u32) -> Result<Decoder> {
        if !vp9_available() {
            return Err(Error::Unsupported("VideoToolbox has no VP9 decoder on this host".into()));
        }
        Ok(Decoder { stream: Stream::Vp9 { width, height, session: None } })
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
            Stream::Vp9 { width, height, session } => {
                if session.is_none() {
                    *session = Some(DecompressionSession::vp9(*width, *height, &vpcc(unit)).map_err(coresim)?);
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
}
