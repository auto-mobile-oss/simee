//! Binary values in JSON answers (#4202). A blob is `{"base64": "…"}`, the same tagged form
//! `db_query`'s `params` take, so a value read from one call can be passed to another. One encoder
//! for every method and platform: a string can't carry bytes losslessly (each platform's lossy
//! conversion differs).

use base64::Engine as _;
use serde_json::{Value, json};

/// `bytes` as a tagged blob: `{"base64": "…"}`.
pub fn to_json(bytes: &[u8]) -> Value {
    json!({"base64": base64::engine::general_purpose::STANDARD.encode(bytes)})
}

/// The bytes of a hex string (either case, no prefix); `None` for an odd length or a non-hex digit.
pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
            Some(digit(pair[0])? << 4 | digit(pair[1])?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_not_text_survive() {
        assert_eq!(to_json(&[0x00, 0xff, 0x10]), json!({"base64": "AP8Q"}));
        assert_eq!(to_json(&[]), json!({"base64": ""}));
    }

    #[test]
    fn hex_reads_either_case_and_refuses_the_rest() {
        assert_eq!(from_hex("00fF10"), Some(vec![0, 0xff, 0x10]));
        assert_eq!(from_hex(""), Some(Vec::new()));
        assert_eq!(from_hex("0"), None);
        assert_eq!(from_hex("zz"), None);
        assert_eq!(from_hex("+1"), None);
    }
}
