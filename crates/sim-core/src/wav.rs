//! `wav`: reading a captured WAV file back, and what is in it (#417).
//!
//! emu's playback tap (`audio capture`) writes the guest's PCM as the guest played it: 16-bit,
//! 32-bit (24 bits left-justified in a `WAVE_FORMAT_EXTENSIBLE` header) or float samples. [`parse`]
//! reads any of those into floats in -1..1, [`Pcm::stats`] measures them the way the iOS capture
//! helper does (frames, duration, RMS, peak, dBFS), and [`peak_frequency`] finds the loudest tone,
//! so a test can say that a known tone the guest played is in the capture. [`Pcm::mono_at`]
//! brings a capture to the 16 kHz mono a speech model takes (`audio_transcribe`, #2952).
//!
//! Input is untrusted: chunk sizes are checked against the bytes there are, and a data chunk whose
//! size is the streaming "unknown" (`0xFFFFFFFF`) or larger than the file (a capture that was
//! never finalized) is read as far as the file goes.

use crate::resample::Resampler;

/// The samples of a WAV file, interleaved, as floats in -1..1.
#[derive(Clone, Debug, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// What [`Pcm::stats`] measures, over every sample of every channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub frames: u64,
    pub duration_ms: u64,
    pub rms: f64,
    pub peak: f64,
    /// The RMS in dB relative to full scale; -160 for silence (the iOS helper's floor).
    pub dbfs: f64,
}

const TAG_PCM: u16 = 1;
const TAG_FLOAT: u16 = 3;
const TAG_EXTENSIBLE: u16 = 0xFFFE;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Reads a RIFF/WAVE file's samples: PCM 16 or 32 bits, or float 32 bits, plain or extensible.
pub fn parse(bytes: &[u8]) -> Result<Pcm, String> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut at = 12;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(bytes, at + 4).ok_or("cut short")? as usize;
        let body = at + 8;
        if id == b"fmt " {
            let fmt = bytes.get(body..body + size.min(40)).filter(|f| f.len() >= 16).ok_or("a `fmt ` chunk cut short")?;
            let mut tag = u16_at(fmt, 0).ok_or("fmt")?;
            if tag == TAG_EXTENSIBLE {
                // The subformat GUID's first two bytes are the plain tag.
                tag = u16_at(fmt, 24).ok_or("an extensible `fmt ` chunk without its subformat")?;
            }
            format = Some((tag, u16_at(fmt, 2).ok_or("fmt")?, u32_at(fmt, 4).ok_or("fmt")?, u16_at(fmt, 14).ok_or("fmt")?));
        } else if id == b"data" {
            let (tag, channels, rate, bits) = format.ok_or("a `data` chunk before the `fmt ` chunk")?;
            if channels == 0 || rate == 0 {
                return Err(format!("{channels} channels at {rate} Hz"));
            }
            let data = &bytes[body..body.saturating_add(size).min(bytes.len())];
            let samples: Vec<f32> = match (tag, bits) {
                (TAG_PCM, 16) => data.as_chunks::<2>().0.iter().map(|&s| f32::from(i16::from_le_bytes(s)) / 32768.0).collect(),
                (TAG_PCM, 32) => data.as_chunks::<4>().0.iter().map(|&s| i32::from_le_bytes(s) as f32 / 2_147_483_648.0).collect(),
                (TAG_FLOAT, 32) => data.as_chunks::<4>().0.iter().map(|&s| f32::from_le_bytes(s).clamp(-1.0, 1.0)).collect(),
                _ => return Err(format!("unsupported sample format: tag {tag}, {bits} bits")),
            };
            let whole = samples.len() - samples.len() % usize::from(channels);
            let mut samples = samples;
            samples.truncate(whole);
            return Ok(Pcm { rate, channels, samples });
        }
        // Chunks are padded to an even size.
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    Err("no `data` chunk".into())
}

impl Pcm {
    /// Whole frames (one sample per channel).
    pub fn frames(&self) -> u64 {
        (self.samples.len() / usize::from(self.channels.max(1))) as u64
    }

    pub fn stats(&self) -> Stats {
        let frames = self.frames();
        let n = self.samples.len();
        let sum_sq: f64 = self.samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        let rms = if n > 0 { (sum_sq / n as f64).sqrt() } else { 0.0 };
        let peak = self.samples.iter().fold(0f32, |m, &s| m.max(s.abs()));
        Stats {
            frames,
            duration_ms: frames * 1000 / u64::from(self.rate.max(1)),
            rms,
            peak: f64::from(peak),
            dbfs: if rms > 0.0 { 20.0 * rms.log10() } else { -160.0 },
        }
    }

    /// The channels averaged into one.
    pub fn mono(&self) -> Vec<f32> {
        let c = usize::from(self.channels.max(1));
        self.samples.chunks_exact(c).map(|f| f.iter().sum::<f32>() / c as f32).collect()
    }

    /// The channels averaged into one, at `rate` (a speech model's [`SPEECH_HZ`]). Going down,
    /// a low-pass first keeps what is above the new Nyquist rate from folding into the band that
    /// is kept; then [`Resampler`] interpolates. Every input frame counts: the last one isn't held
    /// back.
    pub fn mono_at(&self, rate: u32) -> Vec<f32> {
        let mono = self.mono();
        if rate == 0 || rate == self.rate || mono.is_empty() {
            return mono;
        }
        let mono = if rate < self.rate { low_pass(&mono, 0.45 * f64::from(rate) / f64::from(self.rate)) } else { mono };
        let last = mono[mono.len() - 1];
        let mut input = mono.into_iter().chain(std::iter::once(last)).map(|s| [s, s]);
        let mut rs = Resampler::new(self.rate, rate);
        std::iter::from_fn(|| rs.next(|| input.next())).map(|f| f[0]).collect()
    }
}

/// The rate a speech model (Whisper) takes its audio at.
pub const SPEECH_HZ: u32 = 16_000;

/// Taps of [`low_pass`]'s filter: odd, so it is centered on a sample.
const LOW_PASS_TAPS: usize = 63;

/// `samples` through a Hann-windowed sinc low-pass with its cutoff at `cutoff` cycles per sample
/// (0..0.5), unity gain at DC, centered (no delay); the edges are padded with silence.
fn low_pass(samples: &[f32], cutoff: f64) -> Vec<f32> {
    let half = (LOW_PASS_TAPS / 2) as isize;
    let mut taps: Vec<f64> = (-half..=half)
        .map(|i| {
            let x = i as f64;
            let sinc = if i == 0 { 2.0 * cutoff } else { (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x) };
            let hann = 0.5 + 0.5 * (std::f64::consts::PI * x / (half as f64 + 1.0)).cos();
            sinc * hann
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    let n = samples.len() as isize;
    (0..n)
        .map(|at| {
            let mut acc = 0.0;
            for (k, t) in taps.iter().enumerate() {
                let i = at + k as isize - half;
                if (0..n).contains(&i) {
                    acc += t * f64::from(samples[i as usize]);
                }
            }
            acc as f32
        })
        .collect()
}

/// The frequency in Hz of the strongest tone in `samples` (mono, at `rate`), from a Hann-windowed
/// FFT over the loudest stretch of at most 2^15 samples, refined between bins by a parabola
/// through the peak's log magnitudes. `None` for fewer than 64 samples or silence. The DC bin is
/// left out.
pub fn peak_frequency(samples: &[f32], rate: u32) -> Option<f64> {
    if samples.len() < 64 || rate == 0 {
        return None;
    }
    // The largest power of two that fits.
    let cap = samples.len().min(1 << 15);
    let n = if cap.is_power_of_two() { cap } else { cap.next_power_of_two() / 2 };
    // The loudest window: a capture often starts and ends with silence the guest queued.
    let step = (n / 2).max(1);
    let energy = |at: usize| samples[at..at + n].iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
    let start = (0..=samples.len() - n).step_by(step).map(|at| (at, energy(at))).max_by(|a, b| a.1.total_cmp(&b.1))?.0;
    let mut re: Vec<f64> = samples[start..start + n]
        .iter()
        .enumerate()
        .map(|(i, &s)| f64::from(s) * (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()))
        .collect();
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);
    let mag: Vec<f64> = (0..n / 2).map(|k| re[k].hypot(im[k])).collect();
    let (k, &m) = mag.iter().enumerate().skip(1).max_by(|a, b| a.1.total_cmp(b.1))?;
    if m <= 1e-9 {
        return None;
    }
    let offset = match (mag.get(k - 1), mag.get(k + 1)) {
        (Some(&a), Some(&c)) if a > 0.0 && c > 0.0 => {
            let (a, b, c) = (a.ln(), m.ln(), c.ln());
            let d = a - 2.0 * b + c;
            if d.abs() > f64::EPSILON { 0.5 * (a - c) / d } else { 0.0 }
        }
        _ => 0.0,
    };
    Some((k as f64 + offset) * f64::from(rate) / n as f64)
}

/// An in-place iterative radix-2 FFT; `re.len()` is a power of two.
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -2.0 * std::f64::consts::PI / len as f64;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (angle * k as f64).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// A WAV file of 16-bit `samples` (interleaved over `channels`), as emu's tap writes one: for
/// tests and fixtures.
pub fn encode_s16(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&TAG_PCM.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// `seconds` of a `hz` sine at `amplitude` (0..1 of full scale), 16-bit, the same on every
/// channel: a known tone for tests.
pub fn tone_s16(hz: f64, rate: u32, channels: u16, seconds: f64, amplitude: f64) -> Vec<i16> {
    let frames = (f64::from(rate) * seconds) as usize;
    (0..frames)
        .flat_map(|i| {
            let v = (amplitude * 32767.0 * (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin()) as i16;
            std::iter::repeat_n(v, usize::from(channels))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_at_the_same_rate_is_every_frame() {
        let pcm = Pcm { rate: 16_000, channels: 2, samples: vec![0.5, -0.5, 0.25, 0.75, 1.0, 0.0] };
        assert_eq!(pcm.mono_at(16_000), [0.0, 0.5, 0.5], "averaged, the last frame not held back");
        assert_eq!(Pcm { rate: 16_000, channels: 1, samples: Vec::new() }.mono_at(SPEECH_HZ), Vec::<f32>::new());
    }

    #[test]
    fn a_48k_stereo_tone_becomes_16k_mono_with_its_frequency_and_level() {
        let pcm = parse(&encode_s16(48_000, 2, &tone_s16(440.0, 48_000, 2, 1.0, 0.5))).expect("parse");
        let speech = pcm.mono_at(SPEECH_HZ);
        assert!((15_998..=16_000).contains(&speech.len()), "{}", speech.len());
        let hz = peak_frequency(&speech, SPEECH_HZ).expect("a tone");
        assert!((hz - 440.0).abs() < 2.0, "{hz}");
        let rms = (speech.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / speech.len() as f64).sqrt();
        assert!((rms - 0.5 / 2f64.sqrt()).abs() < 0.01, "a speech-band tone keeps its level: {rms}");
    }

    #[test]
    fn going_down_filters_what_would_fold_into_the_speech_band() {
        // 15 kHz at 48 kHz folds to 1 kHz at 16 kHz if samples are only picked.
        let pcm = parse(&encode_s16(48_000, 1, &tone_s16(15_000.0, 48_000, 1, 0.5, 0.5))).expect("parse");
        let speech = pcm.mono_at(SPEECH_HZ);
        let rms = (speech.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / speech.len() as f64).sqrt();
        assert!(rms < 0.5 / 2f64.sqrt() / 4.0, "at least 12 dB down: {rms}");
    }

    #[test]
    fn going_up_interpolates() {
        let pcm = Pcm { rate: 8_000, channels: 1, samples: vec![0.0, 1.0, 0.0] };
        assert_eq!(pcm.mono_at(16_000), [0.0, 0.5, 1.0, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_tone_reads_back_with_its_level_and_frequency() {
        let wav = encode_s16(48_000, 2, &tone_s16(1000.0, 48_000, 2, 0.5, 0.5));
        let pcm = parse(&wav).expect("parse");
        assert_eq!((pcm.rate, pcm.channels, pcm.frames()), (48_000, 2, 24_000));
        let s = pcm.stats();
        assert_eq!(s.duration_ms, 500);
        // A sine's RMS is its amplitude over root two.
        assert!((s.rms - 0.5 / 2f64.sqrt()).abs() < 1e-3, "{s:?}");
        assert!((s.peak - 0.5).abs() < 1e-3, "{s:?}");
        assert!((s.dbfs - (-9.03)).abs() < 0.05, "{s:?}");
        let hz = peak_frequency(&pcm.mono(), pcm.rate).expect("a tone");
        assert!((hz - 1000.0).abs() < 2.0, "{hz}");
    }

    #[test]
    fn the_peak_is_found_between_bins_and_past_leading_silence() {
        for (hz, rate) in [(440.0, 44_100), (2_637.0, 48_000), (97.0, 16_000)] {
            let mut samples = vec![0i16; rate as usize / 2];
            samples.extend(tone_s16(hz, rate, 1, 0.4, 0.3));
            samples.extend(vec![0i16; rate as usize / 4]);
            let pcm = parse(&encode_s16(rate, 1, &samples)).expect("parse");
            let found = peak_frequency(&pcm.mono(), rate).expect("a tone");
            assert!((found - hz).abs() < hz * 0.005 + 1.0, "{hz} Hz at {rate}: found {found}");
        }
    }

    #[test]
    fn silence_has_no_peak_and_the_ios_floor() {
        let pcm = parse(&encode_s16(48_000, 1, &[0; 4800])).expect("parse");
        assert_eq!(peak_frequency(&pcm.mono(), 48_000), None);
        let s = pcm.stats();
        assert_eq!((s.frames, s.rms, s.peak, s.dbfs), (4800, 0.0, 0.0, -160.0));
        assert_eq!(peak_frequency(&[0.1; 10], 48_000), None, "too short");
    }

    #[test]
    fn an_unfinalized_or_extensible_capture_still_reads() {
        // A streaming header (sizes 0xFFFFFFFF) over 32-bit samples, as an S24 capture's.
        let mut wav = encode_s16(8_000, 1, &[]);
        wav[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        wav[20..22].copy_from_slice(&TAG_EXTENSIBLE.to_le_bytes());
        wav[34..36].copy_from_slice(&32u16.to_le_bytes());
        // Grow `fmt ` to 40 bytes with the PCM subformat.
        let mut ext = wav[..36].to_vec();
        ext[16..20].copy_from_slice(&40u32.to_le_bytes());
        ext.extend_from_slice(&22u16.to_le_bytes());
        ext.extend_from_slice(&24u16.to_le_bytes());
        ext.extend_from_slice(&4u32.to_le_bytes());
        ext.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
        ext.extend_from_slice(&wav[36..44]);
        for v in [i32::MAX, i32::MIN, 0] {
            ext.extend_from_slice(&v.to_le_bytes());
        }
        ext.extend_from_slice(&[1, 2]); // A sample cut short.
        let pcm = parse(&ext).expect("parse");
        assert_eq!(pcm.samples.len(), 3);
        assert!((pcm.stats().peak - 1.0).abs() < 1e-6);
    }

    #[test]
    fn malformed_files_are_refused() {
        assert!(parse(b"").is_err());
        assert!(parse(b"RIFF\0\0\0\0WAVE").expect_err("no data").contains("no `data`"));
        let mut wav = encode_s16(8_000, 1, &[1, 2]);
        wav[34..36].copy_from_slice(&8u16.to_le_bytes());
        assert!(parse(&wav).expect_err("8 bits").contains("unsupported"));
        let mut wav = encode_s16(8_000, 1, &[1, 2]);
        wav[22..24].copy_from_slice(&0u16.to_le_bytes());
        assert!(parse(&wav).is_err(), "no channels");
        // A huge chunk size doesn't read past the end.
        let mut wav = encode_s16(8_000, 1, &[1, 2]);
        wav[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&wav).is_err());
    }
}
