//! CtrlProxy's IME commit requests and the host's deadline for them (#3487), from the contract
//! `ondevice/test/fixtures/ime-commit-contract.json` that `ImeCommitContractTest.kt` shares.
//!
//! A commit types a text through the device's input connection one inline-format segment at a time,
//! so the host waits longer for a text with more segments and more characters. A host timeout
//! shorter than the device's own bound cancels a commit that would have succeeded, so these
//! constants and the segmenter follow the Kotlin exactly.

use serde_json::{Map, Value, json};

use super::{ProtocolError, Request};

/// The host's deadline: `BASE_MS + PER_SEGMENT_MS * (segments - 1) + PER_CHAR_MS * utf16_len`, at most [`CAP_MS`].
pub const BASE_MS: u64 = 10_000;
pub const PER_SEGMENT_MS: u64 = 750;
/// Per UTF-16 code unit, not per grapheme.
pub const PER_CHAR_MS: u64 = 150;
pub const CAP_MS: u64 = 25_000;

/// How many segments the device splits `text` into: each inline format span (a triple backtick,
/// or a backtick, `**`, `~~`, `*`, `_` or `~` span of one or more characters on one line) ends a
/// segment, trailing text after the last span is one more, and any text has at least one.
pub fn segment_count(text: &str) -> usize {
    let b = text.as_bytes();
    let (mut i, mut spans, mut cut) = (0, 0, 0);
    while i < b.len() {
        match span_end(b, i) {
            Some(end) => {
                spans += 1;
                cut = end;
                i = end;
            }
            None => i += 1,
        }
    }
    let total = spans + usize::from(cut < b.len());
    total.max(1)
}

/// The end of the span starting at `i`, trying the Kotlin regex's alternatives in its order.
fn span_end(b: &[u8], i: usize) -> Option<usize> {
    if b[i..].starts_with(b"```") {
        return Some(i + 3);
    }
    // (opening, closing) delimiters, in the alternation's order.
    const DELIMS: [(&[u8], u8); 6] = [(b"`", b'`'), (b"**", b'*'), (b"~~", b'~'), (b"*", b'*'), (b"_", b'_'), (b"~", b'~')];
    DELIMS.iter().find_map(|&(open, c)| {
        let rest = b[i..].strip_prefix(open)?;
        let body = rest.iter().take_while(|&&x| x != c && x != b'\n').count();
        // The close is the delimiter again (twice for `**` and `~~`), after at least one body byte.
        let close = &rest[body..];
        (body > 0 && close.starts_with(&open[..1].repeat(open.len()))).then_some(i + open.len() + body + open.len())
    })
}

/// The host's timeout for committing `text`, in milliseconds.
pub fn timeout_ms(text: &str) -> u64 {
    let segments = segment_count(text) as u64;
    let units = text.encode_utf16().count() as u64;
    (BASE_MS + PER_SEGMENT_MS * (segments - 1) + PER_CHAR_MS * units).min(CAP_MS)
}

/// How a commit reaches the field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivery {
    #[default]
    Type,
    /// Key events sent by the input method, for printable ASCII: editors that react to keystrokes.
    KeyEvents,
    /// Empty the field (the text must be empty).
    ClearField,
}

/// `request_commit_text` with the host's deadline for `text`.
pub fn commit_text(text: &str, delivery: Delivery) -> Result<Request, ProtocolError> {
    let mut f = json!({ "text": text, "timeoutMs": timeout_ms(text) });
    match delivery {
        Delivery::Type => {}
        Delivery::KeyEvents => f["delivery"] = "keyEvents".into(),
        Delivery::ClearField => f["delivery"] = "clearField".into(),
    }
    Request::new("request_commit_text", f)
}

/// The editor's text and selection before an insert, so the device can tell where the text landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrecedingState {
    pub text: String,
    pub selection_start: u32,
    pub selection_end: u32,
}

/// The optional fields of `request_insert_text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InsertOptions {
    pub preceding_state: Option<PrecedingState>,
    pub expected_suffix: Option<String>,
    pub accepts_caret_not_placed: bool,
}

/// `request_insert_text`.
pub fn insert_text(text: &str, opts: &InsertOptions) -> Result<Request, ProtocolError> {
    let mut f = Map::new();
    f.insert("text".into(), text.into());
    if let Some(p) = &opts.preceding_state {
        f.insert("precedingState".into(), json!({ "text": p.text, "selectionStart": p.selection_start, "selectionEnd": p.selection_end }));
    }
    if let Some(s) = &opts.expected_suffix {
        f.insert("expectedSuffix".into(), s.as_str().into());
    }
    if opts.accepts_caret_not_placed {
        f.insert("acceptsCaretNotPlaced".into(), true.into());
    }
    Request::new("request_insert_text", Value::Object(f))
}

/// `request_list_keyboard_profiles`, naming the catalog versions this client understands.
pub fn list_keyboard_profiles(supported_catalog_versions: &[u32]) -> Result<Request, ProtocolError> {
    Request::new("request_list_keyboard_profiles", json!({ "supportedCatalogVersions": supported_catalog_versions }))
}

/// `request_set_keyboard_profile`.
pub fn set_keyboard_profile(profile_id: &str) -> Result<Request, ProtocolError> {
    Request::new("request_set_keyboard_profile", json!({ "profileId": profile_id }))
}

#[cfg(test)]
mod tests;
