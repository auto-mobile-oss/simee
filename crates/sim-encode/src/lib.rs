//! Real-time H.264 from simee's frame sources, as Annex B access units with presentation times
//! stamped at capture: what `simee-rtc`'s publisher sends.
//!
//! - [`annexb`]: VideoToolbox's length-prefixed samples to Annex B, and the cached SPS/PPS put in
//!   front of every IDR.
//! - [`pacing`]: when to encode: the source's frame callbacks, an fps cap, an idle heartbeat that
//!   re-encodes the last frame on a static screen, and strictly increasing timestamps.
//! - [`stream`]: the loop that ties a [`stream::Source`] to an [`stream::Encoder`], with the
//!   keyframe and bitrate [`stream::Controls`] a publisher's feedback drives.
//! - [`hub`]: one encoder per device, shared by every consumer of its video (WHIP streams, recorders):
//!   subscribers over bounded queues, an IDR for each late joiner, merged keyframe and bitrate requests.
//! - [`EncoderConfig`]: profile (Constrained Baseline or Main), hardware policy, fps, bitrate and
//!   its ceiling, keyframe interval, the largest output size.
//! - `vt` (macOS): `VtEncoder`, a real-time `VTCompressionSession` (no frame reordering), and
//!   `Decoder`, a persistent `VTDecompressionSession` (H.264, and VP9 where `vp9_available`) whose
//!   pictures are IOSurface-backed BGRA pixel buffers: the recordings player's decoder and the
//!   check that the encoder's output decodes. `source` (macOS): `IosSource` wraps the
//!   device's framebuffer `IOSurface` as the pixel buffer (no copy, no color conversion on the
//!   CPU); [`AndroidSource`] copies emu's RGBA frames into an IOSurface-backed pool (one copy).
//! - `openh264` (Linux and Windows, `openh264` feature): `OpenH264Encoder`, Cisco's OpenH264 built from source,
//!   real time, no frame reordering, and a `Decoder` that checks that output decodes.
//!   [`i420`] turns the frames a software encoder is given (RGBA or BGRA) into BT.709 4:2:0 and
//!   scales them to `max_size`, on reused buffers; `linux_source` (Linux): [`AndroidSource`] gives
//!   emu's RGBA frames as they are, a [`Picture`].
//!
//!   [`seed_watch`]: when an iOS framebuffer has a new frame: its frame callback, with a re-check of the seed
//!   after one, or polling the seed where callbacks don't fire.
//!
//!   [`run_frames`] (macOS, Linux): the frames of an app that runs on the host itself, read where the app drew them.
//!
//! Elsewhere, and on Linux and Windows without the `openh264` feature, there is no encoder
//! ([`Error::Unsupported`]); the pure parts build and test everywhere. Design and measurements:
//! `docs/streaming.md`.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod android_frames;
pub mod annexb;
mod config;
pub mod highlight;
pub mod hub;
pub mod i420;
#[cfg(target_os = "linux")]
mod linux_source;
pub mod mov;
pub mod offline;
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
mod openh264;
pub mod pacing;
pub mod prores;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod run_frames;
pub mod seed_watch;
#[cfg(target_os = "macos")]
mod source;
pub mod stream;
#[cfg(target_os = "macos")]
mod vt;

#[cfg(target_os = "macos")]
pub use android_frames::{HeldSurface, SurfaceLink};
pub use config::{EncoderConfig, Hardware, MAX_CRF, Profile, output_size};
pub use i420::{Converter, I420, Picture, PixelOrder, Pixels, Raster};
#[cfg(target_os = "linux")]
pub use linux_source::AndroidSource;
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
pub use openh264::{Decoded, Decoder, OpenH264Encoder};
#[cfg(target_os = "macos")]
pub use source::{AndroidSource, IosSource};
pub use stream::{AccessUnit, Controls, Encoder, Flow, Source, Stats};
#[cfg(target_os = "macos")]
pub use vt::{Decoder, VtEncoder, vp9_available, vp9_support};

/// Whether this build can encode a device's frames: VideoToolbox on macOS, OpenH264 on Linux when
/// built with the `openh264` feature. On Windows the `openh264` feature builds the encoder and
/// the decoder, but no frame source yet (`android_frames` needs #250's transport), so this stays
/// false there and streaming says so.
pub fn available() -> bool {
    cfg!(target_os = "macos") || cfg!(all(target_os = "linux", feature = "openh264"))
}

/// The host's real-time encoder: `VtEncoder` on macOS, `OpenH264Encoder` on Linux with the
/// `openh264` feature. The choice is made here, by this crate's own features, so a caller never
/// repeats it under a feature of its own: a crate that did saw `available()` say yes (some other
/// crate switched `openh264` on) and its own copy of the choice say no (#4340).
#[cfg(target_os = "macos")]
pub type HostEncoder = VtEncoder;
/// The host's real-time encoder (OpenH264 here).
#[cfg(all(target_os = "linux", feature = "openh264"))]
pub type HostEncoder = OpenH264Encoder;
/// The encoder of a build that has none: it can't be made, so it never runs.
#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
pub enum HostEncoder {}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
impl<P> Encoder<P> for HostEncoder {
    fn encode(&mut self, _: &P, _: std::time::Duration, _: bool) -> Result<Vec<AccessUnit>> {
        match *self {}
    }

    fn set_bitrate(&mut self, _: u64) -> Result<()> {
        match *self {}
    }
}

/// Makes the host's encoder for `config`; [`Error::Unsupported`] where [`available`] is false.
pub fn host_encoder(config: EncoderConfig) -> Result<HostEncoder> {
    #[cfg(target_os = "macos")]
    return VtEncoder::new(config);
    #[cfg(all(target_os = "linux", feature = "openh264"))]
    return OpenH264Encoder::new(config);
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
    {
        let _ = config;
        Err(Error::Unsupported("this build has no H.264 encoder; build with --features openh264".into()))
    }
}

/// What can go wrong encoding.
#[derive(Debug)]
pub enum Error {
    /// No encoder on this platform, or none that meets the configuration (no hardware encoder
    /// when one is required, Constrained Baseline before macOS 12).
    Unsupported(String),
    /// A malformed argument or bitstream.
    InvalidInput(String),
    /// The encoder (or decoder) refused or failed.
    Encoder(String),
    /// The frame source is gone or broken: the device stopped, its display socket closed.
    Source(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
            Error::InvalidInput(m) => write!(f, "invalid input: {m}"),
            Error::Encoder(m) => write!(f, "encoder: {m}"),
            Error::Source(m) => write!(f, "frame source: {m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;
