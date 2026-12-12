//! Bundle JSON: one leading byte-order mark, nesting of at most 64, no repeated member names (an
//! escaped spelling of a name counts as the same name), then ordinary JSON. Text a JavaScript
//! `JSON.parse` accepts but a strict decoder cannot represent (a lone surrogate escape, a number
//! beyond the double range) is told apart, so a spec can answer `spec_invalid` for it.

use super::{BundleCode, BundleError, MAX_JSON_DEPTH, Result};
use serde_json::Value;
use std::collections::HashSet;

pub(super) struct Document {
    pub value: Value,
    /// The text that was decoded, without the byte-order mark.
    pub text: String,
}

/// Decodes `bytes`; every failure is `code`, except unrepresentable values: `value_failure`.
pub(super) fn parse(bytes: &[u8], code: BundleCode, path: &str, value_failure: Option<BundleCode>) -> Result<Document> {
    let refuse = |code| BundleError::new(code, path.to_owned());
    const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
    let body = bytes.strip_prefix(BOM).unwrap_or(bytes);
    if body.starts_with(BOM) {
        return Err(refuse(code));
    }
    let text = std::str::from_utf8(body).map_err(|_| refuse(code))?;
    let mut scanner = Scanner { bytes: text.as_bytes(), text, offset: 0 };
    scanner.value(0).map_err(|_| refuse(code))?;
    let (repaired, unrepresentable) = repair(text);
    let value = serde_json::from_str(&repaired).map_err(|_| refuse(code))?;
    if unrepresentable {
        return Err(refuse(value_failure.unwrap_or(code)));
    }
    Ok(Document { value, text: text.to_owned() })
}

struct Invalid;

struct Scanner<'a> {
    bytes: &'a [u8],
    text: &'a str,
    offset: usize,
}

impl Scanner<'_> {
    fn current(&self) -> Option<u8> {
        self.bytes.get(self.offset).copied()
    }

    fn space(&mut self) {
        while matches!(self.current(), Some(9 | 10 | 13 | 32)) {
            self.offset += 1;
        }
    }

    fn take(&mut self, byte: u8) -> std::result::Result<(), Invalid> {
        self.space();
        if self.current() != Some(byte) {
            return Err(Invalid);
        }
        self.offset += 1;
        Ok(())
    }

    /// The decoded key, or the raw token where a lone surrogate keeps it from decoding.
    fn string(&mut self) -> std::result::Result<String, Invalid> {
        let start = self.offset;
        self.take(b'"')?;
        while let Some(byte) = self.current() {
            self.offset += 1;
            if byte == b'"' {
                let token = &self.text[start..self.offset];
                return Ok(serde_json::from_str::<String>(token).unwrap_or_else(|_| token.to_owned()));
            }
            if byte == b'\\' {
                self.current().ok_or(Invalid)?;
                self.offset += 1;
            }
        }
        Err(Invalid)
    }

    fn value(&mut self, depth: usize) -> std::result::Result<(), Invalid> {
        if depth > MAX_JSON_DEPTH {
            return Err(Invalid);
        }
        self.space();
        match self.current() {
            Some(b'{') => self.object(depth),
            Some(b'[') => {
                self.offset += 1;
                self.space();
                if self.current() != Some(b']') {
                    loop {
                        self.value(depth + 1)?;
                        self.space();
                        if self.current() != Some(b',') {
                            break;
                        }
                        self.offset += 1;
                    }
                }
                self.take(b']')
            }
            Some(b'"') => self.string().map(drop),
            _ => {
                let start = self.offset;
                while self.current().is_some_and(|b| !matches!(b, 9 | 10 | 13 | 32 | b',' | b']' | b'}')) {
                    self.offset += 1;
                }
                if self.offset > start { Ok(()) } else { Err(Invalid) }
            }
        }
    }

    fn object(&mut self, depth: usize) -> std::result::Result<(), Invalid> {
        self.offset += 1;
        self.space();
        let mut seen = HashSet::new();
        if self.current() != Some(b'}') {
            loop {
                self.space();
                let key = self.string()?;
                if !seen.insert(key) {
                    return Err(Invalid);
                }
                self.take(b':')?;
                self.value(depth + 1)?;
                self.space();
                if self.current() != Some(b',') {
                    break;
                }
                self.offset += 1;
            }
        }
        self.take(b'}')
    }
}

/// `text` with each lone surrogate escape replaced by U+FFFD and each overflowing number by 0,
/// and whether any was.
fn repair(text: &str) -> (String, bool) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut flagged = false;
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string && byte == b'\\' {
            index += escape(text, index, &mut out, &mut flagged);
            continue;
        }
        if byte == b'"' {
            in_string = !in_string;
        } else if !in_string && (byte == b'-' || byte.is_ascii_digit()) {
            let end =
                (index..bytes.len()).find(|&i| !matches!(bytes[i], b'0'..=b'9' | b'+' | b'-' | b'.' | b'E' | b'e')).unwrap_or(bytes.len());
            let token = &text[index..end];
            if token.parse::<f64>().is_ok_and(|n| !n.is_finite()) {
                flagged = true;
                out.push('0');
            } else {
                out.push_str(token);
            }
            index = end;
            continue;
        }
        // Copy the whole character: `index` always sits on a boundary.
        let width = text[index..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&text[index..index + width]);
        index += width;
    }
    (out, flagged)
}

fn hex4(text: &str, at: usize) -> Option<u32> {
    let digits = text.get(at..at + 4)?;
    digits.bytes().all(|b| b.is_ascii_hexdigit()).then(|| u32::from_str_radix(digits, 16).ok()).flatten()
}

/// Copies the escape at `start` (a backslash) and returns its length.
fn escape(text: &str, start: usize, out: &mut String, flagged: &mut bool) -> usize {
    let bytes = text.as_bytes();
    let unit = (bytes.get(start + 1) == Some(&b'u')).then(|| hex4(text, start + 2)).flatten().filter(|u| (0xD800..=0xDFFF).contains(u));
    let Some(unit) = unit else {
        let width = 1 + text[start + 1..].chars().next().map_or(0, char::len_utf8);
        out.push_str(&text[start..start + width]);
        return width;
    };
    let paired = unit < 0xDC00
        && bytes.get(start + 6) == Some(&b'\\')
        && bytes.get(start + 7) == Some(&b'u')
        && hex4(text, start + 8).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low));
    if paired {
        out.push_str(&text[start..start + 12]);
        return 12;
    }
    *flagged = true;
    out.push_str("\\uFFFD");
    6
}
