//! `audio_transcribe` (#2952): a WAV file's speech as text, offline. Needs no device: a capture
//! from `audio_capture_stop {path}` (either platform) or any WAV the host has.
//!
//! The file is read with `sim_core::wav`, brought to 16 kHz mono (`Pcm::mono_at`) and handed to
//! a [`Transcriber`]. The real one is Whisper on candle ([`whisper`]), behind the `transcribe`
//! cargo feature so the default build carries no ML dependencies; without it the method says how
//! to get it. Tests drive the method with a fake engine.

use std::time::Instant;

use serde_json::{Value, json};
use sim_core::wav::SPEECH_HZ;
use sim_core::whisper::{self, Model};

use crate::params::{need_str, str_param};

#[cfg(feature = "transcribe")]
mod whisper_engine;

pub const METHODS: &[&str] = &["audio_transcribe"];

/// The longest audio transcribed in one call: 10 minutes, about a minute of CPU for the tiny model.
pub const MAX_SECONDS: u64 = 600;

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// A stretch of speech and its text.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// A speech-to-text engine over 16 kHz mono samples in -1..1.
pub trait Transcriber {
    /// `language` is an ISO 639-1 code (`en`), already checked against the model.
    fn transcribe(&mut self, speech: &[f32], language: Option<&str>) -> Result<Vec<Segment>, String>;
}

/// The biggest file read: past this, even 8 channels of 32-bit 48 kHz audio is over [`MAX_SECONDS`].
const MAX_BYTES: u64 = 1 << 30;

pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    debug_assert_eq!(method, "audio_transcribe");
    let model = whisper::model(str_param(p, "model").unwrap_or(whisper::DEFAULT_MODEL))?;
    // What the call asks is checked before an engine loads (or says it isn't in this build).
    need_str(p, "path")?;
    language(model, p)?;
    let mut engine = engine(model)?;
    run(engine.as_mut(), model, p)
}

#[cfg(feature = "transcribe")]
fn engine(model: &'static Model) -> Result<Box<dyn Transcriber>, String> {
    Ok(Box::new(whisper_engine::Whisper::load(model)?))
}

#[cfg(not(feature = "transcribe"))]
fn engine(model: &'static Model) -> Result<Box<dyn Transcriber>, String> {
    Err(format!(
        "audio_transcribe: this simee has no speech engine; build it with `cargo build -p simee --features transcribe` (Whisper \
         {} on candle; the model is fetched on first use)",
        model.name
    ))
}

/// The language asked for, lowercased, checked against `model`.
fn language(model: &Model, p: &Value) -> Result<Option<String>, String> {
    let Some(lang) = str_param(p, "language") else { return Ok(None) };
    let lang = lang.to_ascii_lowercase();
    if lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(format!("language `{lang}`: give an ISO 639-1 code such as `en`"));
    }
    if model.english_only && lang != "en" {
        return Err(format!("{} is English only: it can't transcribe `{lang}`", model.name));
    }
    Ok(Some(lang))
}

/// The whole of the regular file at the absolute `path`, refused past `cap` bytes.
///
/// A relative path would resolve against the server's directory, and a device or FIFO (`/dev/zero`)
/// passes any size check and never ends. The path is checked before it is opened, so a FIFO isn't
/// opened (which would wait for a writer); the opened handle is checked again, and the read is
/// bounded whatever its metadata says.
fn read_capped(path: &str, cap: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;

    if !std::path::Path::new(path).is_absolute() {
        return Err(format!("{path}: give an absolute path"));
    }
    let regular = |meta: &std::fs::Metadata| -> Result<(), String> {
        if !meta.is_file() {
            return Err(format!("{path}: not a regular file"));
        }
        if meta.len() > cap {
            return Err(format!("{path}: {} bytes is more than audio_transcribe reads ({cap})", meta.len()));
        }
        Ok(())
    };
    regular(&std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?)?;
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{path}: {e}"))?;
    regular(&meta)?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(cap + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err(format!("{path}: more than audio_transcribe reads ({cap} bytes)"));
    }
    Ok(bytes)
}

/// Runs `audio_transcribe` on `engine`, which transcribes for `model`.
pub(crate) fn run(engine: &mut dyn Transcriber, model: &Model, p: &Value) -> Result<Value, String> {
    let path = need_str(p, "path")?;
    let language = language(model, p)?;
    let bytes = read_capped(path, MAX_BYTES)?;
    let pcm = sim_core::wav::parse(&bytes).map_err(|e| format!("{path}: {e}"))?;
    let duration_ms = pcm.stats().duration_ms;
    if duration_ms > MAX_SECONDS * 1000 {
        return Err(format!("{path}: {} s of audio; audio_transcribe takes at most {MAX_SECONDS} s: split it", duration_ms / 1000));
    }
    let speech = pcm.mono_at(SPEECH_HZ);
    let started = Instant::now();
    let segments = if speech.is_empty() { Vec::new() } else { engine.transcribe(&speech, language.as_deref())? };
    let segments: Vec<Segment> =
        segments.into_iter().map(|s| Segment { text: s.text.trim().to_owned(), ..s }).filter(|s| !s.text.is_empty()).collect();
    let text = segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
    Ok(json!({
        "text": text,
        "segments": segments.iter().map(|s| json!({"start_ms": s.start_ms, "end_ms": s.end_ms, "text": s.text})).collect::<Vec<_>>(),
        "model": model.name,
        "language": language.or_else(|| model.english_only.then(|| "en".to_owned())),
        "path": path,
        "duration_ms": duration_ms,
        "sample_rate": pcm.rate,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    }))
}

#[cfg(test)]
mod tests;
