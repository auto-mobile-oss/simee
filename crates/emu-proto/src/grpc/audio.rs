//! `AudioFormat` and `AudioPacket` from the stock emulator's `emulator_controller.proto`
//! (package `android.emulation.control`), what its `streamAudio` and `injectAudio` carry, and
//! their samples as stereo `f32` frames.

/// The service's path prefix; methods are `<SERVICE>/<name>`.
pub const SERVICE: &str = "/android.emulation.control.EmulatorController";

/// The highest rate stock takes; above it a call is INVALID_ARGUMENT.
pub const MAX_RATE: u32 = 48_000;
/// The lowest rate `injectAudio` takes here (telephony's 8 kHz): a lower one would make each
/// packet's real-time length, and the pacing that follows it, needlessly long. `streamAudio`
/// takes stock's 1 Hz.
pub const MIN_RATE: u32 = 8_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    /// `AUD_FMT_U8`: unsigned 8-bit, 128 is silence.
    U8,
    /// `AUD_FMT_S16`: signed 16-bit little-endian.
    S16,
}

/// Stock's `DeliveryMode`: unspecified lets the emulator pace the client; realtime overwrites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unspecified,
    Realtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub rate: u32,
    /// 1 (`Mono`) or 2 (`Stereo`).
    pub channels: u8,
    pub format: SampleFormat,
    pub mode: Mode,
}

impl Default for AudioFormat {
    /// The proto's defaults: every field 0.
    fn default() -> Self {
        AudioFormat { rate: 0, channels: 1, format: SampleFormat::U8, mode: Mode::Unspecified }
    }
}

impl AudioFormat {
    pub fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * if self.format == SampleFormat::S16 { 2 } else { 1 }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        super::proto::put_varint_field(&mut out, 1, u64::from(self.rate));
        super::proto::put_varint_field(&mut out, 2, u64::from(self.channels == 2));
        super::proto::put_varint_field(&mut out, 3, u64::from(self.format == SampleFormat::S16));
        super::proto::put_varint_field(&mut out, 4, u64::from(self.mode == Mode::Realtime));
        out
    }

    pub fn decode(b: &[u8]) -> Option<AudioFormat> {
        let mut f = AudioFormat::default();
        for (field, value) in super::proto::fields(b)? {
            let super::proto::Value::Varint(v) = value else { continue };
            match field {
                1 => f.rate = u32::try_from(v).unwrap_or(u32::MAX),
                2 => f.channels = if v == 1 { 2 } else { 1 },
                3 => f.format = if v == 1 { SampleFormat::S16 } else { SampleFormat::U8 },
                4 => f.mode = if v == 1 { Mode::Realtime } else { Mode::Unspecified },
                _ => {}
            }
        }
        Some(f)
    }

    /// Why stock refuses this `streamAudio` output format (INVALID_ARGUMENT), if it does: a rate
    /// of 1 Hz to 48 kHz.
    pub fn check_stream(&self) -> Result<(), String> {
        self.check_rate(1)
    }

    /// Why this server refuses an `injectAudio` format: stock's range with the floor at
    /// [`MIN_RATE`].
    pub fn check_inject(&self) -> Result<(), String> {
        self.check_rate(MIN_RATE)
    }

    fn check_rate(&self, min: u32) -> Result<(), String> {
        if !(min..=MAX_RATE).contains(&self.rate) {
            return Err(format!("sampling rate {} Hz is not in {min}..={MAX_RATE}", self.rate));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioPacket {
    pub format: Option<AudioFormat>,
    /// Unix time in microseconds.
    pub timestamp_us: u64,
    pub audio: Vec<u8>,
}

impl AudioPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.audio.len() + 32);
        if let Some(f) = &self.format {
            super::proto::put_bytes_field(&mut out, 1, &f.encode());
        }
        super::proto::put_varint_field(&mut out, 2, self.timestamp_us);
        super::proto::put_bytes_field(&mut out, 3, &self.audio);
        out
    }

    pub fn decode(b: &[u8]) -> Option<AudioPacket> {
        let mut p = AudioPacket::default();
        for (field, value) in super::proto::fields(b)? {
            match (field, value) {
                (1, super::proto::Value::Bytes(f)) => p.format = Some(AudioFormat::decode(f)?),
                (2, super::proto::Value::Varint(t)) => p.timestamp_us = t,
                (3, super::proto::Value::Bytes(a)) => p.audio = a.to_vec(),
                _ => {}
            }
        }
        Some(p)
    }
}

/// A stereo frame, left then right, in -1.0..=1.0.
pub type Frame = [f32; 2];

/// Appends `data`'s whole frames in `format` to `out` (mono to both sides).
pub fn decode_samples(format: &AudioFormat, data: &[u8], out: &mut Vec<Frame>) {
    let step = format.frame_bytes().max(1);
    let sample = |b: &[u8], i: usize| match format.format {
        SampleFormat::S16 => f32::from(i16::from_le_bytes([b[2 * i], b[2 * i + 1]])) / 32_768.0,
        SampleFormat::U8 => (f32::from(b[i]) - 128.0) / 128.0,
    };
    for f in data.chunks_exact(step) {
        let l = sample(f, 0);
        out.push(if format.channels == 2 { [l, sample(f, 1)] } else { [l, l] });
    }
}

/// Appends `frames` in `format` to `out` (mono is the mean of the sides; NaN is silence).
pub fn encode_samples(format: &AudioFormat, frames: &[Frame], out: &mut Vec<u8>) {
    let mut put = |v: f32| {
        let v = if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
        match format.format {
            SampleFormat::S16 => out.extend_from_slice(&((v * 32_767.0).round() as i16).to_le_bytes()),
            SampleFormat::U8 => out.push((v * 127.0 + 128.0).round() as u8),
        }
    };
    for &[l, r] in frames {
        if format.channels == 2 {
            put(l);
            put(r);
        } else {
            put((l + r) / 2.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_match_automobiles_encoding() {
        // AutoMobile's `encodeAudioFormat({ samplingRate: 48000, channels: "mono", format: "s16" })`
        // writes every field, defaults included.
        let f = AudioFormat { rate: 48_000, channels: 1, format: SampleFormat::S16, mode: Mode::Unspecified };
        assert_eq!(f.encode(), [0x08, 0x80, 0xf7, 0x02, 0x10, 0x00, 0x18, 0x01, 0x20, 0x00]);
        assert_eq!(AudioFormat::decode(&f.encode()), Some(f));
        assert_eq!(AudioFormat::decode(&[]), Some(AudioFormat::default()), "an empty message is all defaults");
        assert!(AudioFormat { rate: 96_000, ..f }.check_stream().is_err());
        assert!(AudioFormat { rate: 96_000, ..f }.check_inject().is_err());
        assert!(AudioFormat::default().check_stream().is_err(), "rate 0");
        assert!(AudioFormat::default().check_inject().is_err(), "rate 0");
        assert!(AudioFormat { rate: 7_999, ..f }.check_inject().is_err(), "below 8 kHz");
        assert!(AudioFormat { rate: 8_000, ..f }.check_inject().is_ok());
        assert!(AudioFormat { rate: 1, ..f }.check_stream().is_ok(), "stock's floor");
        assert!(AudioFormat { rate: 48_000, ..f }.check_stream().is_ok());

        let p = AudioPacket { format: Some(f), timestamp_us: 1_700_000_000_000_000, audio: vec![1, 2, 3, 4] };
        assert_eq!(AudioPacket::decode(&p.encode()), Some(p.clone()));
        let bare = AudioPacket { format: None, ..p };
        assert_eq!(AudioPacket::decode(&bare.encode()), Some(bare));
        assert_eq!(AudioPacket::decode(&[0x0a, 0x02, 0x08]), None, "a truncated format");
    }

    #[test]
    fn samples_convert_both_ways() {
        let s16m = AudioFormat { rate: 16_000, channels: 1, format: SampleFormat::S16, mode: Mode::Unspecified };
        let mut frames = Vec::new();
        decode_samples(&s16m, &[0x00, 0x80, 0x00, 0x40, 0x01], &mut frames);
        assert_eq!(frames, [[-1.0, -1.0], [0.5, 0.5]], "a trailing partial frame is ignored");
        let mut out = Vec::new();
        encode_samples(&s16m, &[[1.0, 0.0], [f32::NAN, 0.0], [-2.0, -2.0]], &mut out);
        assert_eq!(out, [0x00, 0x40, 0, 0, 0x01, 0x80], "mean, NaN silence, clamped");

        let u8s = AudioFormat { channels: 2, format: SampleFormat::U8, ..s16m };
        frames.clear();
        decode_samples(&u8s, &[128, 0, 255, 128], &mut frames);
        assert_eq!(frames, [[0.0, -1.0], [127.0 / 128.0, 0.0]]);
        out.clear();
        encode_samples(&u8s, &frames, &mut out);
        assert_eq!(out, [128, 1, 254, 128]);
    }
}
