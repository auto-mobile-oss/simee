//! Comparing secret tokens. Needs no entropy source, so it builds on wasm too.

/// Whether two tokens are equal, in time that doesn't depend on where they first differ.
pub fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_token_compares_whole_tokens() {
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "xyz"));
        assert!(!same_token("abc", "abcd"));
        assert!(same_token("", ""));
    }
}
