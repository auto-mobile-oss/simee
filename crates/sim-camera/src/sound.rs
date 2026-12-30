//! Sound for an app on host ART: what [`crate::codec`] decodes with where the format is a sound's. A unit is one AAC access unit
//! (with an ADTS header or without) or one Opus packet; what comes out is interleaved 16-bit samples, the channels in the order
//! Android has them (left, right, center, low, back, side).

#[cfg(any(feature = "aac", feature = "opus"))]
use crate::error::Error;
use crate::error::Result;

#[cfg(feature = "aac")]
pub(crate) const AAC: &str = "audio/mp4a-latm";
#[cfg(feature = "opus")]
pub(crate) const OPUS: &str = "audio/opus";

/// Samples of one unit.
#[derive(Debug, PartialEq)]
pub(crate) struct Pcm {
    pub rate: u32,
    pub channels: u32,
    /// 16 bits each, little-endian.
    pub bytes: Vec<u8>,
}

/// One stream of sound.
pub(crate) trait SoundDecoder: Send {
    /// What the stream's container says of it: an `AudioSpecificConfig`, or Opus's identification header. Anything else there is (an Opus
    /// stream's delays, which Android passes apart) is ignored.
    fn configure(&mut self, config: &[u8]) -> Result<()>;
    /// Nothing for a unit whose samples are all to be left out.
    fn decode(&mut self, unit: &[u8]) -> Result<Option<Pcm>>;
    /// Forgets what was decoded, and keeps the configuration.
    fn reset(&mut self) -> Result<()>;
}

pub(crate) fn decoder(format: &str) -> Option<Box<dyn SoundDecoder>> {
    match format {
        #[cfg(feature = "aac")]
        AAC => Some(Box::new(aac::Aac::default())),
        #[cfg(feature = "opus")]
        OPUS => Some(Box::new(opus::Opus::default())),
        _ => None,
    }
}

#[cfg(any(feature = "aac", feature = "opus"))]
fn bytes(samples: impl Iterator<Item = i16>) -> Vec<u8> {
    samples.flat_map(i16::to_le_bytes).collect()
}

#[cfg(any(feature = "aac", feature = "opus"))]
#[allow(clippy::cast_possible_truncation, reason = "it is clamped to what fits")]
fn sample(s: f32) -> i16 {
    (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[cfg(feature = "aac")]
mod aac {
    use super::{Error, Pcm, Result, SoundDecoder, bytes, sample};
    use crate::decoder::guarded;

    #[derive(Default)]
    pub(super) struct Aac {
        config: Option<Vec<u8>>,
        decoder: rusty_aac::AacDecoder,
        /// The rate, channels and size of what was decoded last.
        last: Option<(u32, u32, usize)>,
    }

    fn error(e: &rusty_aac::Error) -> Error {
        Error::Capture(format!("AAC: {e}"))
    }

    impl SoundDecoder for Aac {
        fn configure(&mut self, config: &[u8]) -> Result<()> {
            self.decoder = guarded("AAC", || rusty_aac::AacDecoder::with_config_bytes(config).map_err(|e| error(&e)))?;
            self.config = Some(config.to_vec());
            Ok(())
        }

        fn decode(&mut self, unit: &[u8]) -> Result<Option<Pcm>> {
            let decoder = &mut self.decoder;
            let got = guarded("AAC", || match decoder.decode(unit, None) {
                Err(rusty_aac::Error::Again) => Ok(None),
                // A damaged unit can say it has more than any sound has.
                Ok(a) if !(1..=8).contains(&a.channels) => Err(Error::Unsupported(format!("AAC with {} channels", a.channels))),
                other => other.map(Some).map_err(|e| error(&e)),
            });
            match (got, self.last) {
                (Ok(None), _) => Ok(None),
                (Ok(Some(a)), _) => {
                    let pcm = Pcm { rate: a.sample_rate, channels: a.channels.into(), bytes: bytes(a.samples.iter().map(|&s| sample(s))) };
                    self.last = Some((pcm.rate, pcm.channels, pcm.bytes.len()));
                    Ok(Some(pcm))
                }
                // Android's plays silence for a unit it can't decode, and goes on.
                (Err(_), Some((rate, channels, size))) => Ok(Some(Pcm { rate, channels, bytes: vec![0; size] })),
                (Err(e), None) => Err(e),
            }
        }

        fn reset(&mut self) -> Result<()> {
            match self.config.take() {
                Some(config) => self.configure(&config),
                None => {
                    self.decoder = rusty_aac::AacDecoder::new();
                    Ok(())
                }
            }
        }
    }
}

#[cfg(feature = "opus")]
mod opus {
    use super::{Error, Pcm, Result, SoundDecoder, bytes, sample};
    use crate::decoder::guarded;

    const RATE: i32 = 48_000;
    /// Where each of the channels Opus has in Vorbis's order goes in Android's, by how many there are.
    const ORDER: [&[usize]; 8] = [
        &[0],
        &[0, 1],
        &[0, 2, 1],
        &[0, 1, 2, 3],
        &[0, 2, 1, 3, 4],
        &[0, 2, 1, 5, 3, 4],
        &[0, 2, 1, 6, 5, 3, 4],
        &[0, 2, 1, 7, 5, 6, 3, 4],
    ];

    struct Stream {
        decoder: opus_pure::OpusMSDecoder,
        channels: usize,
        gain: f32,
        /// Frames left out at the start, and after a seek too: Android leaves out as much then, not RFC 7845's 80 ms.
        delay: usize,
        /// Frames still to leave out.
        skip: usize,
    }

    #[derive(Default)]
    pub(super) struct Opus {
        stream: Option<Stream>,
        out: Vec<f32>,
        whole: Vec<i16>,
    }

    fn error(e: &opus_pure::Error) -> Error {
        Error::Capture(format!("Opus: {e}"))
    }

    impl SoundDecoder for Opus {
        fn configure(&mut self, config: &[u8]) -> Result<()> {
            if !config.starts_with(b"OpusHead") {
                return Ok(());
            }
            let bad = || Error::Invalid("not an Opus header".into());
            let &[channels, skip0, skip1, _, _, _, _, gain0, gain1, family, ref table @ ..] = config.get(9..).ok_or_else(bad)? else {
                return Err(bad());
            };
            let decoder = opus_pure::OpusMSDecoder::new(RATE, channels.into(), family).map_err(|e| error(&e))?;
            let layout = decoder.layout();
            if family != 0 {
                let [streams, coupled, mapping @ ..] = table else { return Err(bad()) };
                if usize::from(*streams) != layout.nb_streams
                    || usize::from(*coupled) != layout.nb_coupled_streams
                    || mapping.get(..channels.into()) != Some(&layout.mapping[..])
                {
                    return Err(Error::Unsupported("Opus with channels in an order of its own".into()));
                }
            }
            let gain = f32::from(i16::from_le_bytes([gain0, gain1]));
            let delay = u16::from_le_bytes([skip0, skip1]).into();
            self.stream = Some(Stream {
                decoder,
                channels: channels.into(),
                gain: if gain == 0.0 { 1.0 } else { 10f32.powf(gain / (20.0 * 256.0)) },
                delay,
                skip: delay,
            });
            Ok(())
        }

        fn decode(&mut self, unit: &[u8]) -> Result<Option<Pcm>> {
            let s = self.stream.as_mut().ok_or_else(|| Error::Invalid("Opus without its header".into()))?;
            let most = opus_pure::MAX_PACKET_SAMPLES;
            let (out, whole) = (&mut self.out, &mut self.whole);
            // As Android's decoder: without a gain a loud passage is bent, not cut off.
            let bent = s.gain == 1.0;
            let frames = guarded("Opus", || {
                if bent {
                    whole.resize(most * s.channels, 0);
                    s.decoder.decode_s16(unit, most, whole)
                } else {
                    out.resize(most * s.channels, 0.0);
                    s.decoder.decode(unit, most, out)
                }
                .map_err(|e| error(&e))
            })?;
            let from = s.skip.min(frames);
            s.skip -= from;
            if from == frames {
                return Ok(None);
            }
            let (order, gain) = (ORDER[s.channels - 1], s.gain);
            let places = (from..frames).flat_map(|f| order.iter().map(move |c| f * order.len() + c));
            let bytes = if bent { bytes(places.map(|i| whole[i])) } else { bytes(places.map(|i| sample(out[i] * gain))) };
            Ok(Some(Pcm { rate: RATE.unsigned_abs(), channels: order.len() as u32, bytes }))
        }

        fn reset(&mut self) -> Result<()> {
            let Some(s) = &mut self.stream else { return Ok(()) };
            s.skip = s.delay;
            s.decoder.reset_state().map_err(|e| error(&e))
        }
    }
}

#[cfg(all(test, feature = "aac", feature = "opus"))]
mod tests {
    use super::*;

    /// A tone in each channel, as many whole waves a second as `tones` says.
    fn tones(rate: usize, frames: usize, tones: &[f32]) -> Vec<f32> {
        (0..frames).flat_map(|f| tones.iter().map(move |t| (f as f32 / rate as f32 * t * std::f32::consts::TAU).sin() * 0.4)).collect()
    }

    /// How much of `tone` one channel of `bytes` has: about 0.4 for what [`tones`] made.
    fn heard(pcm: &[u8], channels: usize, channel: usize, rate: f32, tone: f32) -> f32 {
        let all: Vec<f32> = pcm.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0).collect();
        let one: Vec<f32> = all.iter().skip(channel).step_by(channels).copied().collect();
        let (mut a, mut b) = (0.0, 0.0);
        for (i, s) in one.iter().enumerate() {
            let at = i as f32 / rate * tone * std::f32::consts::TAU;
            a += s * at.sin();
            b += s * at.cos();
        }
        2.0 * a.hypot(b) / one.len() as f32
    }

    fn aac(rate: u32) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut encoder = rusty_aac::AacEncoder::new(rusty_aac::AacEncoderConfig { bitrate_bps: 128_000, ..Default::default() });
        encoder.push_pcm(&tones(rate as usize, 1024 * 40, &[440.0, 1000.0]), 2, rate).expect("taken");
        encoder.finish();
        let units = std::iter::from_fn(|| encoder.next_packet().ok()).map(|p| p.data).collect();
        (rusty_aac::audio_specific_config_bytes(rate, 2), units)
    }

    #[test]
    fn aac_sounds_as_it_was_and_a_bad_unit_is_silence() {
        let (config, units) = aac(44_100);
        let mut d = decoder(AAC).expect("built in");
        assert!(d.decode(&units[4]).is_err(), "a bare unit says nothing of its rate");
        d.configure(&config).expect("configured");
        let all: Vec<Pcm> = units.iter().map(|u| d.decode(u).expect("decoded").expect("samples")).collect();
        assert!(all.iter().all(|p| (p.rate, p.channels, p.bytes.len()) == (44_100, 2, 4096)));
        let middle: Vec<u8> = all[8..32].iter().flat_map(|p| p.bytes.clone()).collect();
        for (channel, its, other) in [(0, 440.0, 1000.0), (1, 1000.0, 440.0)] {
            assert!((heard(&middle, 2, channel, 44_100.0, its) - 0.4).abs() < 0.02);
            assert!(heard(&middle, 2, channel, 44_100.0, other) < 0.02);
        }
        assert_eq!(d.decode(&[0xff; 9]).expect("silence").expect("samples").bytes, vec![0; 4096]);
        assert!(d.decode(&[]).expect("nothing").is_none());
        d.reset().expect("reset");
        assert_eq!(d.decode(&units[0]).expect("decoded").as_ref(), Some(&all[0]), "it starts again as it did");
        assert!(d.configure(&[]).is_err());
    }

    fn head(channels: u8, skip: u16, gain: i16, more: &[u8]) -> Vec<u8> {
        let mut h = b"OpusHead\x01".to_vec();
        h.push(channels);
        h.extend(skip.to_le_bytes());
        h.extend(48_000u32.to_le_bytes());
        h.extend(gain.to_le_bytes());
        h.extend(more);
        h
    }

    fn opus() -> Vec<Vec<u8>> {
        let mut encoder = opus_pure::OpusEncoder::new(48_000, 2, opus_pure::Application::Audio).expect("an encoder");
        let mut packet = [0; 4000];
        let sound = tones(48_000, 960 * 40, &[440.0, 1000.0]);
        sound.chunks(960 * 2).map(|f| encoder.encode(f, 960, &mut packet).map(|n| packet[..n].to_vec()).expect("encoded")).collect()
    }

    #[test]
    fn opus_sounds_as_it_was_without_its_delay() {
        let packets = opus();
        let mut d = decoder(OPUS).expect("built in");
        assert!(d.decode(&packets[0]).is_err());
        d.configure(&head(2, 312, 0, &[0])).expect("configured");
        // Android's other two: the delay and the time to catch up, in nanoseconds.
        d.configure(&6_500_000i64.to_le_bytes()).expect("ignored");
        let all: Vec<Pcm> = packets.iter().map(|u| d.decode(u).expect("decoded").expect("samples")).collect();
        assert_eq!((all[0].rate, all[0].channels, all[0].bytes.len(), all[1].bytes.len()), (48_000, 2, (960 - 312) * 4, 960 * 4));
        let middle: Vec<u8> = all[8..32].iter().flat_map(|p| p.bytes.clone()).collect();
        for (channel, its, other) in [(0, 440.0, 1000.0), (1, 1000.0, 440.0)] {
            assert!((heard(&middle, 2, channel, 48_000.0, its) - 0.4).abs() < 0.03);
            assert!(heard(&middle, 2, channel, 48_000.0, other) < 0.03);
        }
        d.reset().expect("reset");
        assert_eq!(d.decode(&packets[4]).expect("decoded").expect("samples").bytes.len(), (960 - 312) * 4, "as at the start");

        // Half as loud: 6 dB less.
        d.configure(&head(2, 0, -6 * 256, &[0])).expect("configured");
        let soft: Vec<u8> = packets.iter().flat_map(|p| d.decode(p).expect("decoded").expect("samples").bytes).collect();
        let middle = &soft[8 * 3840..32 * 3840];
        assert!((heard(middle, 2, 0, 48_000.0, 440.0) - 0.2).abs() < 0.02);
    }

    #[test]
    fn opus_with_six_channels_has_them_where_android_does() {
        let mut encoder = opus_pure::OpusMSEncoder::new(48_000, 6, 1, opus_pure::Application::Audio).expect("an encoder");
        encoder.set_bitrate(510_000);
        // Vorbis's order: left, center, right, back left, back right, low.
        let given = [300.0, 500.0, 700.0, 900.0, 1100.0, 60.0];
        let mut packet = [0; 8000];
        let mut d = decoder(OPUS).expect("built in");
        d.configure(&head(6, 0, 0, &[1, 4, 2, 0, 4, 1, 2, 3, 5])).expect("configured");
        let mut all = Vec::new();
        for f in tones(48_000, 960 * 40, &given).chunks(960 * 6) {
            let n = encoder.encode(f, 960, &mut packet).expect("encoded");
            all.extend(d.decode(&packet[..n]).expect("decoded").expect("samples").bytes);
        }
        let middle = &all[8 * 960 * 12..33 * 960 * 12];
        for (channel, tone) in [300.0, 700.0, 500.0, 60.0, 900.0, 1100.0].into_iter().enumerate() {
            let here = heard(middle, 6, channel, 48_000.0, tone);
            assert!((here - 0.4).abs() < 0.06, "channel {channel} has {here} of {tone}");
        }
        assert!(d.configure(&head(6, 0, 0, &[1, 4, 2, 4, 0, 1, 2, 3, 5])).is_err(), "another order");
        for cut in
            [&b"OpusHead"[..], &head(2, 0, 0, &[])[..], &head(6, 0, 0, &[1, 4])[..], &head(0, 0, 0, &[0])[..], &head(9, 0, 0, &[1])[..]]
        {
            assert!(d.configure(cut).is_err(), "{cut:?}");
        }
    }

    #[test]
    fn damaged_sound_is_an_answer() {
        let (config, units) = aac(48_000);
        let mut seed = 7u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for (format, config, units) in [(AAC, config, units), (OPUS, head(2, 312, 0, &[0]), opus())] {
            let mut d = decoder(format).expect("built in");
            d.configure(&config).expect("configured");
            for unit in units.iter().cycle().take(600) {
                let mut unit = unit.clone();
                for _ in 0..next() % 5 {
                    let at = next() % unit.len();
                    unit[at] = next().to_le_bytes()[0];
                }
                if next() % 8 == 0 {
                    unit.truncate(next() % unit.len());
                }
                if let Ok(Some(p)) = d.decode(&unit) {
                    assert!(p.bytes.len() <= 5760 * 8 * 2 && p.channels <= 8, "{} bytes, {} channels", p.bytes.len(), p.channels);
                }
            }
        }
    }
}
