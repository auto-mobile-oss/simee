//! `speech`: the pure side of `audio_synthesize` (#2950): what the host's speech engine is asked,
//! the cache key a phrase's WAV is kept under, and a WAV's duration read from its header alone.
//!
//! The engine on Linux is `espeak-ng`, run with an argv list (never a shell); [`espeak_args`]
//! builds that list so a text that starts with `-` is still text.

use sha2::{Digest, Sha256};

/// `espeak-ng`'s voice when the call names none.
pub const DEFAULT_VOICE: &str = "en-us";
/// Words per minute when the call names no rate (`espeak-ng`'s own default).
pub const DEFAULT_RATE: u32 = 175;
/// The range of rates `espeak-ng` accepts.
pub const RATES: std::ops::RangeInclusive<u32> = 80..=450;
/// The longest text one call speaks, in bytes.
pub const MAX_TEXT: usize = 4_000;

/// A voice name as `espeak-ng -v` takes it (`en-us`, `en+f3`, `de`): letters, digits and `+-_`,
/// not starting with `-` so it can't pass for an option.
pub fn check_voice(voice: &str) -> Result<(), String> {
    let ok = !voice.is_empty()
        && voice.len() <= 40
        && !voice.starts_with('-')
        && voice.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'_'));
    if ok { Ok(()) } else { Err(format!("voice `{voice}`: a name like `en-us` or `en+f3` (letters, digits, `+`, `-`, `_`)")) }
}

/// The words per minute asked for, checked against [`RATES`].
pub fn check_rate(rate: u32) -> Result<u32, String> {
    if RATES.contains(&rate) { Ok(rate) } else { Err(format!("rate {rate}: words per minute from {} to {}", RATES.start(), RATES.end())) }
}

/// The text to speak, checked: not blank, no NUL, at most [`MAX_TEXT`] bytes.
pub fn check_text(text: &str) -> Result<&str, String> {
    if text.trim().is_empty() {
        return Err("text is empty".into());
    }
    if text.contains('\0') {
        return Err("text has a NUL byte".into());
    }
    if text.len() > MAX_TEXT {
        return Err(format!("text is {} bytes; at most {MAX_TEXT}", text.len()));
    }
    Ok(text)
}

/// `espeak-ng`'s arguments to write `text` to the WAV at `out`. `--` ends the options, so a text
/// such as `-h` is spoken, not parsed.
pub fn espeak_args(voice: &str, rate: u32, text: &str, out: &str) -> Vec<String> {
    ["-w", out, "-v", voice, "-s", &rate.to_string(), "--", text].map(str::to_owned).to_vec()
}

/// The cache key of a phrase: SHA-256 over the engine, voice, rate and text (each length-prefixed
/// so no two tuples share a byte string), as 64 hex digits.
pub fn cache_key(engine: &str, voice: &str, rate: u32, text: &str) -> String {
    let mut h = Sha256::new();
    for field in [engine, voice, &rate.to_string(), text] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The length of a WAV file's audio in milliseconds, from its `fmt ` and `data` chunk headers,
/// without decoding a sample. A `data` size that is unknown (`0xFFFFFFFF`, as `espeak-ng` writes
/// to a pipe) or past the file's end counts the bytes there are. Any sample format.
pub fn wav_duration_ms(bytes: &[u8]) -> Result<u64, String> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut at = 12;
    let mut frame: Option<(u64, u64)> = None; // (bytes per frame, rate)
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(bytes, at + 4).ok_or("cut short")? as usize;
        let body = at + 8;
        if id == b"fmt " {
            if size < 16 {
                return Err(format!("a `fmt ` chunk of {size} bytes"));
            }
            let channels = u64::from(u16_at(bytes, body + 2).ok_or("a `fmt ` chunk cut short")?);
            let rate = u64::from(u32_at(bytes, body + 4).ok_or("a `fmt ` chunk cut short")?);
            let bits = u64::from(u16_at(bytes, body + 14).ok_or("a `fmt ` chunk cut short")?);
            let width = channels * bits.div_ceil(8);
            if width == 0 || rate == 0 {
                return Err(format!("{channels} channels of {bits} bits at {rate} Hz"));
            }
            frame = Some((width, rate));
        } else if id == b"data" {
            let (width, rate) = frame.ok_or("a `data` chunk before the `fmt ` chunk")?;
            let len = size.min(bytes.len() - body) as u64;
            return Ok(len / width * 1000 / rate);
        }
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    Err("no `data` chunk".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav::{encode_s16, tone_s16};

    #[test]
    fn the_arguments_end_options_before_the_text() {
        assert_eq!(espeak_args("en-us", 175, "-h now", "/tmp/a.wav"), ["-w", "/tmp/a.wav", "-v", "en-us", "-s", "175", "--", "-h now"]);
    }

    #[test]
    fn voices_that_could_be_options_or_shell_text_are_refused() {
        for ok in ["en-us", "en+f3", "de", "en_gb"] {
            assert!(check_voice(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-v", "--stdin", "en us", "en;rm", "a/b", &"x".repeat(41)] {
            assert!(check_voice(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rates_and_text_are_bounded() {
        assert_eq!(check_rate(80), Ok(80));
        assert_eq!(check_rate(450), Ok(450));
        assert!(check_rate(79).is_err() && check_rate(451).is_err());
        assert_eq!(check_text("hi"), Ok("hi"));
        assert!(check_text("  \n").is_err());
        assert!(check_text("a\0b").is_err());
        assert!(check_text(&"a".repeat(MAX_TEXT + 1)).is_err());
        assert!(check_text(&"a".repeat(MAX_TEXT)).is_ok());
    }

    #[test]
    fn the_cache_key_changes_with_every_field_and_never_collides_across_a_boundary() {
        let base = cache_key("espeak-ng", "en-us", 175, "hi");
        assert_eq!(base.len(), 64);
        assert_eq!(base, cache_key("espeak-ng", "en-us", 175, "hi"));
        for other in [
            cache_key("piper", "en-us", 175, "hi"),
            cache_key("espeak-ng", "en-gb", 175, "hi"),
            cache_key("espeak-ng", "en-us", 176, "hi"),
            cache_key("espeak-ng", "en-us", 175, "ho"),
            cache_key("espeak-ng", "en-u", 175, "s175hi"),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn duration_comes_from_the_header() {
        let wav = encode_s16(22_050, 1, &tone_s16(440.0, 22_050, 1, 1.5, 0.5));
        assert_eq!(wav_duration_ms(&wav), Ok(1_500));
        let stereo = encode_s16(48_000, 2, &tone_s16(440.0, 48_000, 2, 0.25, 0.5));
        assert_eq!(wav_duration_ms(&stereo), Ok(250));
    }

    #[test]
    fn an_unknown_or_oversized_data_size_counts_the_bytes_there_are() {
        let mut wav = encode_s16(1_000, 1, &vec![0i16; 500]);
        let at = wav.windows(4).position(|w| w == b"data").expect("data") + 4;
        wav[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(wav_duration_ms(&wav), Ok(500));
    }

    #[test]
    fn a_file_that_is_not_a_wav_is_refused() {
        assert!(wav_duration_ms(b"hello").is_err());
        assert!(wav_duration_ms(b"RIFF\0\0\0\0WAVE").is_err());
        let wav = encode_s16(1_000, 1, &[0i16; 4]);
        assert!(wav_duration_ms(&wav[..30]).is_err());
        let mut short = wav.clone();
        short[16..20].copy_from_slice(&8u32.to_le_bytes());
        assert!(wav_duration_ms(&short).is_err());
    }
}
