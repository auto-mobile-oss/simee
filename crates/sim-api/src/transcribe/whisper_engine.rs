//! Whisper on candle, on the CPU (the `transcribe` feature, #2952).
//!
//! The model's files are fetched on first use with emu-sdk's resumable download and moved into
//! `<state dir>/models/whisper-<name>/<revision>/` only once their size and SHA-256 match the
//! pins in `sim_core::whisper`; `$SIMEE_MODEL_BASE_URL` points at a mirror (or `file://` for an
//! offline copy), checked the same way. Decoding is greedy over 30 s windows with no timestamps,
//! as openai's reference does at temperature 0: one segment per window, a window the model calls
//! silence (no-speech probability over 0.6 with a mean log probability under -1) left out.
use std::path::PathBuf;

use candle_core::{D, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{self as w, audio, model};
use sim_core::whisper::{self, Model, Vocab};

use super::{Segment, Transcriber};

/// A loaded model and what decoding needs from its tokenizer.
pub struct Whisper {
    model: model::Whisper,
    vocab: Vocab,
    filters: Vec<f32>,
    device: Device,
    /// The tokens every window's decoding starts from.
    prompt: Vec<u32>,
    eot: u32,
    no_speech: Option<u32>,
    /// 0, or -inf for a token the model must not emit.
    suppress: Tensor,
}

fn ml<T>(r: candle_core::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("whisper: {e}"))
}

/// The model's files, fetched and verified if they aren't there yet.
fn files(m: &Model) -> Result<PathBuf, String> {
    let state = crate::state_dir().ok_or("audio_transcribe: no state directory to keep the model in (set SIMEE_STATE_DIR)")?;
    let root = state.join("models");
    let dir = root.join(format!("whisper-{}", m.name)).join(m.revision);
    let mut sdk = emu_sdk::Sdk::new(&root).map_err(|e| e.to_string())?;
    sdk.quiet = true;
    let base = match std::env::var("SIMEE_MODEL_BASE_URL") {
        Ok(b) if !b.is_empty() => {
            if b.ends_with('/') {
                b
            } else {
                b + "/"
            }
        }
        _ => whisper::HUB_URL.to_owned(),
    };
    for f in m.files {
        sdk.fetch_pinned(&m.url(&base, f), f.size, f.sha256, &dir.join(f.name)).map_err(|e| format!("whisper {}: {e}", m.name))?;
    }
    Ok(dir)
}

impl Whisper {
    pub fn load(m: &'static Model) -> Result<Whisper, String> {
        let dir = files(m)?;
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()));
        let config: w::Config = serde_json::from_str(&read("config.json")?).map_err(|e| format!("config.json: {e}"))?;
        let vocab = Vocab::parse(&read("tokenizer.json")?)?;
        let (mels, filters) = whisper::mel_filters(&read("preprocessor_config.json")?)?;
        if mels != config.num_mel_bins {
            return Err(format!("whisper {}: {mels} mel filters for a model of {} mel bins", m.name, config.num_mel_bins));
        }
        let token = |t: &str| vocab.id(t).ok_or_else(|| format!("whisper {}: the tokenizer has no {t}", m.name));
        let (sot, eot, no_timestamps) = (token(w::SOT_TOKEN)?, token(w::EOT_TOKEN)?, token(w::NO_TIMESTAMPS_TOKEN)?);
        let no_speech = w::NO_SPEECH_TOKENS.iter().find_map(|t| vocab.id(t));
        // English-only models take no language or task token.
        let mut prompt = vec![sot];
        if !m.english_only {
            prompt.push(token(w::TRANSCRIBE_TOKEN)?);
        }
        prompt.push(no_timestamps);

        let device = Device::Cpu;
        let weights = dir.join("model.safetensors");
        let data = std::fs::read(&weights).map_err(|e| format!("{}: {e}", weights.display()))?;
        let vb = ml(VarBuilder::from_buffered_safetensors(data, w::DTYPE, &device))?;
        let suppress: Vec<f32> =
            (0..config.vocab_size as u32).map(|i| if config.suppress_tokens.contains(&i) { f32::NEG_INFINITY } else { 0.0 }).collect();
        let suppress = ml(Tensor::new(suppress.as_slice(), &device))?;
        let model = ml(model::Whisper::load(&vb, config))?;
        Ok(Whisper { model, vocab, filters, device, prompt, eot, no_speech, suppress })
    }

    /// One window's text, or None when the model calls it silence.
    fn window(&mut self, mel: &Tensor) -> candle_core::Result<Option<String>> {
        let features = self.model.encoder.forward(mel, true)?;
        let mut tokens = self.prompt.clone();
        let mut sum_logprob = 0.0f64;
        let mut no_speech_prob = 0.0f64;
        let mut produced = 0usize;
        for i in 0..self.model.config.max_target_positions / 2 {
            let t = Tensor::new(tokens.as_slice(), &self.device)?.unsqueeze(0)?;
            let ys = self.model.decoder.forward(&t, &features, i == 0)?;
            if i == 0
                && let Some(ns) = self.no_speech
            {
                let first = self.model.decoder.final_linear(&ys.i(..1)?)?.i(0)?.i(0)?;
                no_speech_prob = f64::from(candle_nn::ops::softmax(&first, 0)?.i(ns as usize)?.to_scalar::<f32>()?);
            }
            let (_, len, _) = ys.dims3()?;
            let logits = self.model.decoder.final_linear(&ys.i((..1, len - 1..))?)?.i(0)?.i(0)?;
            let logits = logits.broadcast_add(&self.suppress)?;
            let next = logits.argmax(D::Minus1)?.to_scalar::<u32>()?;
            if next == self.eot {
                break;
            }
            let logprob = candle_nn::ops::log_softmax(&logits, D::Minus1)?.i(next as usize)?.to_scalar::<f32>()?;
            sum_logprob += f64::from(logprob);
            produced += 1;
            tokens.push(next);
        }
        let mean_logprob = if produced == 0 { f64::NEG_INFINITY } else { sum_logprob / produced as f64 };
        if no_speech_prob > w::NO_SPEECH_THRESHOLD && mean_logprob < w::LOGPROB_THRESHOLD {
            return Ok(None);
        }
        // Text tokens only: every id from end-of-text up is a special or timestamp token.
        let text: Vec<u32> = tokens[self.prompt.len()..].iter().copied().filter(|&t| t < self.eot).collect();
        Ok(Some(self.vocab.decode(&text)))
    }
}

impl Transcriber for Whisper {
    fn transcribe(&mut self, speech: &[f32], _language: Option<&str>) -> Result<Vec<Segment>, String> {
        let mels = self.model.config.num_mel_bins;
        let mel = audio::pcm_to_mel(&self.model.config, speech, &self.filters);
        // pcm_to_mel pads with silence past the audio, so every window but a short tail is whole.
        let frames = mel.len() / mels;
        let mel = ml(Tensor::from_vec(mel, (1, mels, frames), &self.device))?;
        let content = speech.len() / w::HOP_LENGTH;
        let ms = |frame: usize| (frame * w::HOP_LENGTH * 1000 / w::SAMPLE_RATE) as u64;
        let mut segments = Vec::new();
        let mut seek = 0;
        while seek < content {
            let size = w::N_FRAMES.min(frames - seek);
            if let Some(text) = ml(mel.narrow(2, seek, size).and_then(|m| self.window(&m)))? {
                segments.push(Segment { start_ms: ms(seek), end_ms: ms((seek + size).min(content)), text });
            }
            seek += size;
        }
        Ok(segments)
    }
}
