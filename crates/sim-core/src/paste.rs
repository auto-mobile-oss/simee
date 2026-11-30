//! Text entry: which characters go as key events and which as a paste, on both platforms.
//!
//! The key map types US ASCII. Any other character is put on the device's clipboard and pasted.
//! Android pastes with Ctrl+V through emu's clipboard pipe: the console's `clipboard set` joins
//! its words with single spaces, so the exact text travels hex-encoded on `clipboard set-hex` /
//! `clipboard get-hex`. iOS pastes with Cmd+V from the device pasteboard (`simctl pbcopy`), a
//! whole word at a time ([`split_runs_by_word`]) because of UIKit's smart insert.
use crate::hid::keystroke;

/// A stretch of text and how it is entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Characters the key map types; entered as key events.
    Typed(String),
    /// Characters it can't; entered through the clipboard, as one paste.
    Pasted(String),
}

/// Splits `text` into alternating typed and pasted runs, in order. A character is typed when
/// [`keystroke`] has a key for it. Pasting is costly (a clipboard round trip), so a run of
/// untypeable characters is one paste, and a typeable character between two untypeable ones
/// stays inside the paste (typing it would cost two more pastes), unless it is a control
/// character, which only a key event enters.
pub fn split_runs(text: &str) -> Vec<Run> {
    let typeable: Vec<bool> = text.chars().map(|c| keystroke(c).is_some()).collect();
    let chars: Vec<char> = text.chars().collect();
    let mut pasted = vec![false; chars.len()];
    for (i, t) in typeable.iter().enumerate() {
        pasted[i] = !t;
    }
    // Absorb a lone typeable character that sits between two pasted ones.
    for i in 1..chars.len().saturating_sub(1) {
        if !pasted[i] && pasted[i - 1] && pasted[i + 1] && !chars[i].is_control() {
            pasted[i] = true;
        }
    }
    let mut runs: Vec<Run> = Vec::new();
    for (c, p) in chars.into_iter().zip(pasted) {
        match runs.last_mut() {
            Some(Run::Pasted(s)) if p => s.push(c),
            Some(Run::Typed(s)) if !p => s.push(c),
            _ => runs.push(if p { Run::Pasted(c.to_string()) } else { Run::Typed(c.to_string()) }),
        }
    }
    runs
}

/// [`split_runs`], with every word that holds a pasted character pasted whole (a word: a stretch
/// of alphanumeric characters). iOS text fields insert a space around a paste that lands inside a
/// word (UIKit's smart insert: "se" then a pasted "ñ" shows "se ñ"), so iOS pastes from word
/// boundary to word boundary (#1121).
pub fn split_runs_by_word(text: &str) -> Vec<Run> {
    let chars: Vec<char> = text.chars().collect();
    let mut pasted: Vec<bool> = Vec::with_capacity(chars.len());
    for run in split_runs(text) {
        match run {
            Run::Typed(s) => pasted.extend(s.chars().map(|_| false)),
            Run::Pasted(s) => pasted.extend(s.chars().map(|_| true)),
        }
    }
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        if pasted[start..i].contains(&true) {
            pasted[start..i].fill(true);
        }
    }
    let mut runs: Vec<Run> = Vec::new();
    for (c, p) in chars.into_iter().zip(pasted) {
        match runs.last_mut() {
            Some(Run::Pasted(s)) if p => s.push(c),
            Some(Run::Typed(s)) if !p => s.push(c),
            _ => runs.push(if p { Run::Pasted(c.to_string()) } else { Run::Typed(c.to_string()) }),
        }
    }
    runs
}

/// Lower-case hex of `bytes`.
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// The bytes of a hex string (either case). `None` for an odd length or a non-hex digit.
pub fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    let b = hex.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    b.chunks(2).map(|p| Some(digit(p[0])? << 4 | digit(p[1])?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Run {
        Run::Typed(s.into())
    }
    fn p(s: &str) -> Run {
        Run::Pasted(s.into())
    }

    #[test]
    fn ascii_is_all_typed() {
        assert_eq!(split_runs("Hello, world!\n"), [t("Hello, world!\n")]);
        assert!(split_runs("").is_empty());
    }

    #[test]
    fn non_ascii_is_pasted_between_typed_text() {
        assert_eq!(split_runs("na\u{ef}ve idea"), [t("na"), p("\u{ef}"), t("ve idea")]);
        assert_eq!(split_runs("\u{65e5}\u{672c}"), [p("\u{65e5}\u{672c}")]);
        assert_eq!(split_runs("hi \u{1f600}"), [t("hi "), p("\u{1f600}")]);
    }

    #[test]
    fn one_typeable_character_between_pastes_joins_them() {
        assert_eq!(split_runs("\u{e9}a\u{e9}"), [p("\u{e9}a\u{e9}")]);
        // Two in a row are typed: a paste costs more than two keys.
        assert_eq!(split_runs("\u{e9}ab\u{e9}"), [p("\u{e9}"), t("ab"), p("\u{e9}")]);
        // Control keys (Enter, Tab, Escape, Backspace) stay key events: a pasted one would not press the key.
        assert_eq!(split_runs("\u{e9}\u{1b}\u{e9}"), [p("\u{e9}"), t("\u{1b}"), p("\u{e9}")]);
        assert_eq!(split_runs("\u{e9}\n\u{e9}"), [p("\u{e9}"), t("\n"), p("\u{e9}")]);
    }

    #[test]
    fn every_control_character_with_a_key_stays_a_key_between_pastes() {
        for c in (0u8..0x80).map(char::from).filter(|c| c.is_control()) {
            let between = format!("\u{e9}{c}\u{e9}");
            let runs = split_runs(&between);
            if keystroke(c).is_some() {
                assert_eq!(runs, [p("\u{e9}"), t(&c.to_string()), p("\u{e9}")], "{c:?} is a key");
            } else {
                assert_eq!(runs, [p(&between)], "{c:?} has no key, so it is pasted");
            }
        }
        // Backspace, DEL, Escape, Tab, Return.
        for c in ['\u{8}', '\u{7f}', '\u{1b}', '\t', '\r'] {
            assert!(keystroke(c).is_some());
        }
    }

    #[test]
    fn hex_round_trips_every_byte_and_rejects_bad_input() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(hex_decode(&hex_encode(&all)), Some(all));
        assert_eq!(hex_encode("a b\n".as_bytes()), "6120620a");
        assert_eq!(hex_decode("6A"), Some(vec![0x6a]));
        assert_eq!(hex_decode(""), Some(vec![]));
        assert_eq!(hex_decode("6"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode("+1"), None);
    }

    #[test]
    fn a_word_with_a_pasted_character_is_pasted_whole() {
        assert_eq!(
            split_runs_by_word("Cr\u{e8}me br\u{fb}l\u{e9}e, se\u{f1}or ok"),
            [p("Cr\u{e8}me"), t(" "), p("br\u{fb}l\u{e9}e"), t(", "), p("se\u{f1}or"), t(" ok")]
        );
        assert_eq!(split_runs_by_word("abc café \u{65e5}\u{672c}"), [t("abc "), p("café \u{65e5}\u{672c}")]);
    }

    #[test]
    fn ascii_and_emoji_keep_their_runs() {
        assert_eq!(split_runs_by_word("Hello, World!\n"), [t("Hello, World!\n")]);
        // Emoji aren't alphanumeric: the word before stays typed.
        assert_eq!(split_runs_by_word("hi \u{1f600}!"), [t("hi "), p("\u{1f600}"), t("!")]);
        assert!(split_runs_by_word("").is_empty());
    }

    #[test]
    fn control_keys_stay_keys() {
        assert_eq!(split_runs_by_word("\u{65e5}\u{672c}\u{8}\u{8a9e}"), [p("\u{65e5}\u{672c}"), t("\u{8}"), p("\u{8a9e}")]);
        assert_eq!(split_runs_by_word("na\u{ef}ve\nok"), [p("na\u{ef}ve"), t("\nok")]);
    }
}
