//! `whisper`: the pure side of `audio_transcribe`'s Whisper engine (#2952): the model files simee
//! fetches, pinned by revision, size and SHA-256; the tokenizer's vocabulary read from its
//! `tokenizer.json` and token ids decoded back to text (byte-level BPE, no tokenizer library);
//! and the mel filter bank from `preprocessor_config.json`. The engine itself (candle) is
//! `sim-api`'s `transcribe` feature.

use serde_json::Value;

/// One file of a model, pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// A model simee fetches: a Hugging Face repository at a fixed revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    /// What `audio_transcribe {model}` names it.
    pub name: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    /// English only: no language token, and a language other than English is refused.
    pub english_only: bool,
    pub files: &'static [File],
}

pub const MODELS: &[Model] = &[Model {
    name: "tiny.en",
    repo: "openai/whisper-tiny.en",
    revision: "87c7102498dcde7456f24cfd30239ca606ed9063",
    english_only: true,
    files: &[
        File { name: "config.json", size: 1_937, sha256: "b5366317df280f79e6cc366f259f379674f81a8721d458acf2e00680ccb10b1d" },
        File { name: "tokenizer.json", size: 2_405_679, sha256: "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0" },
        File {
            name: "preprocessor_config.json",
            size: 184_990,
            sha256: "9b5cd03a36fbb8a627c64d98a5b5b126ead95a77720723944487311f0110b666",
        },
        File { name: "model.safetensors", size: 151_060_136, sha256: "db59695928ded6043adaef491a53ef4e12da9611184d77c53baa691a60b958ad" },
    ],
}];

/// The model `audio_transcribe` uses when none is named.
pub const DEFAULT_MODEL: &str = "tiny.en";

/// Where models are fetched from: Hugging Face.
pub const HUB_URL: &str = "https://huggingface.co/";

/// The model named `name`, or an error naming the ones there are.
pub fn model(name: &str) -> Result<&'static Model, String> {
    MODELS.iter().find(|m| m.name == name).ok_or_else(|| {
        let known: Vec<&str> = MODELS.iter().map(|m| m.name).collect();
        format!("unknown model `{name}`: simee fetches {}", known.join(", "))
    })
}

impl Model {
    /// The URL of `file` under `base` (ending in `/`): Hugging Face's `resolve` layout.
    pub fn url(&self, base: &str, file: &File) -> String {
        format!("{base}{}/resolve/{}/{}", self.repo, self.revision, file.name)
    }

    /// The pinned file called `name`.
    pub fn file(&self, name: &str) -> Option<&'static File> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// A tokenizer's vocabulary: every id's bytes, and which ids are special.
#[derive(Clone, Debug, Default)]
pub struct Vocab {
    bytes: std::collections::HashMap<u32, Vec<u8>>,
    special: std::collections::HashSet<u32>,
    ids: std::collections::HashMap<String, u32>,
}

/// GPT-2's byte-level alphabet backwards: the character each byte is written as, to the byte.
fn byte_of_char() -> std::collections::HashMap<char, u8> {
    let printable = |b: u8| matches!(b, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
    let mut next = 256u32;
    (0..=255u8)
        .map(|b| {
            let c = if printable(b) {
                char::from(b)
            } else {
                next += 1;
                char::from_u32(next - 1).unwrap_or(char::REPLACEMENT_CHARACTER)
            };
            (c, b)
        })
        .collect()
}

impl Vocab {
    /// Reads a Hugging Face `tokenizer.json` (byte-level BPE).
    pub fn parse(json: &str) -> Result<Vocab, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| format!("tokenizer.json: {e}"))?;
        let model = v.get("model").ok_or("tokenizer.json has no `model`")?;
        let kind = model.get("type").and_then(Value::as_str).unwrap_or("?");
        if kind != "BPE" {
            return Err(format!("tokenizer.json: a {kind} model, not byte-level BPE"));
        }
        let alphabet = byte_of_char();
        let mut vocab = Vocab::default();
        for (token, id) in model.get("vocab").and_then(Value::as_object).ok_or("tokenizer.json has no `model.vocab`")? {
            let id = id.as_u64().and_then(|i| u32::try_from(i).ok()).ok_or_else(|| format!("tokenizer.json: `{token}` has no id"))?;
            // A character outside the alphabet is kept as its UTF-8.
            let bytes = token.chars().flat_map(|c| alphabet.get(&c).map_or_else(|| c.to_string().into_bytes(), |b| vec![*b])).collect();
            vocab.bytes.insert(id, bytes);
            vocab.ids.insert(token.clone(), id);
        }
        for t in v.get("added_tokens").and_then(Value::as_array).into_iter().flatten() {
            let (Some(id), Some(content)) =
                (t.get("id").and_then(Value::as_u64).and_then(|i| u32::try_from(i).ok()), t.get("content").and_then(Value::as_str))
            else {
                continue;
            };
            if t.get("special").and_then(Value::as_bool).unwrap_or(false) {
                vocab.special.insert(id);
            }
            vocab.bytes.insert(id, content.as_bytes().to_vec());
            vocab.ids.insert(content.to_owned(), id);
        }
        Ok(vocab)
    }

    /// The id of a token, special or not (`<|endoftext|>`).
    pub fn id(&self, token: &str) -> Option<u32> {
        self.ids.get(token).copied()
    }

    /// The text of `ids`, special tokens left out; bytes that aren't UTF-8 become U+FFFD.
    pub fn decode(&self, ids: &[u32]) -> String {
        let bytes: Vec<u8> =
            ids.iter().filter(|id| !self.special.contains(id)).filter_map(|id| self.bytes.get(id)).flatten().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// The mel filter bank from a `preprocessor_config.json`: `feature_size` rows of
/// `n_fft / 2 + 1` weights, flattened row by row.
pub fn mel_filters(json: &str) -> Result<(usize, Vec<f32>), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("preprocessor_config.json: {e}"))?;
    let num =
        |k: &str| v.get(k).and_then(Value::as_u64).map(|n| n as usize).ok_or_else(|| format!("preprocessor_config.json has no `{k}`"));
    let (rows, cols) = (num("feature_size")?, num("n_fft")? / 2 + 1);
    let filters: Vec<f32> = v
        .get("mel_filters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flat_map(|row| row.iter().map(|w| w.as_f64().unwrap_or(0.0) as f32))
        .collect();
    let given = v.get("mel_filters").and_then(Value::as_array).map_or(0, Vec::len);
    if given != rows || filters.len() != rows * cols {
        return Err(format!("preprocessor_config.json: `mel_filters` is not {rows} rows of {cols}"));
    }
    Ok((rows, filters))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_model_is_pinned_with_every_file_the_engine_reads() {
        let m = model(DEFAULT_MODEL).expect("pinned");
        assert!(m.english_only);
        let names: Vec<&str> = m.files.iter().map(|f| f.name).collect();
        assert_eq!(names, ["config.json", "tokenizer.json", "preprocessor_config.json", "model.safetensors"]);
        assert_eq!(m.revision.len(), 40, "a commit, not a branch");
        for f in m.files {
            assert_eq!(f.sha256.len(), 64, "{}", f.name);
            assert!(f.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{}", f.name);
            assert!(f.size > 0);
        }
        assert_eq!(
            m.url("https://huggingface.co/", &m.files[0]),
            format!("https://huggingface.co/openai/whisper-tiny.en/resolve/{}/config.json", m.revision)
        );
        let e = model("large-v9").expect_err("unknown");
        assert!(e.contains("unknown model `large-v9`") && e.contains("tiny.en"), "{e}");
    }

    const TOKENIZER: &str = r#"{
        "model": {"type": "BPE", "vocab": {"Hello": 0, "Ġworld": 1, "!": 2, "Ã": 3, "©": 4, "Ċ": 5}},
        "added_tokens": [
            {"id": 6, "content": "<|endoftext|>", "special": true},
            {"id": 7, "content": "<|startoftranscript|>", "special": true},
            {"id": 8, "content": " plain", "special": false}
        ]
    }"#;

    #[test]
    fn token_ids_decode_through_the_byte_level_alphabet() {
        let v = Vocab::parse(TOKENIZER).expect("parse");
        assert_eq!((v.id("<|endoftext|>"), v.id("<|startoftranscript|>"), v.id("!"), v.id("nope")), (Some(6), Some(7), Some(2), None));
        // Ġ is a space, Ċ a newline; Ã© are the two bytes of é.
        assert_eq!(v.decode(&[7, 0, 1, 2, 5, 6]), "Hello world!\n", "special tokens are left out");
        assert_eq!(v.decode(&[3, 4, 8]), "é plain");
        assert_eq!(v.decode(&[3, 99]), "\u{fffd}", "half a character, and an id that isn't there");
    }

    #[test]
    fn a_tokenizer_that_is_not_byte_level_bpe_is_refused() {
        assert!(Vocab::parse("{}").expect_err("no model").contains("tokenizer.json"));
        assert!(Vocab::parse(r#"{"model": {"type": "WordPiece", "vocab": {}}}"#).expect_err("type").contains("WordPiece"));
    }

    #[test]
    fn mel_filters_flatten_row_by_row() {
        let (n, f) = mel_filters(r#"{"feature_size": 2, "n_fft": 4, "mel_filters": [[0.0, 0.5, 1.0], [1.0, 0.5, 0.0]]}"#).expect("parse");
        assert_eq!((n, f), (2, vec![0.0, 0.5, 1.0, 1.0, 0.5, 0.0]));
        let e = mel_filters(r#"{"feature_size": 2, "n_fft": 4, "mel_filters": [[0.0, 0.5]]}"#).expect_err("short");
        assert!(e.contains("2 rows of 3"), "{e}");
    }
}
