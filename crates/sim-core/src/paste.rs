//! Text entry: which characters go as key events and which as a paste, on both platforms.
//!
//! The key map types US ASCII. Any other character is put on the device's clipboard and pasted.
//! Android sets the clipboard through emu's clipboard pipe (the console's `clipboard set` joins
//! its words with single spaces, so the exact text travels hex-encoded on `clipboard set-hex` /
//! `clipboard get-hex`), pastes with KEYCODE_PASTE over adb, and pastes such text whole
//! ([`split_runs_whole`]). iOS pastes with Cmd+V from the device pasteboard (`simctl pbcopy`), a
//! whole word at a time ([`split_runs_by_word`]) because of UIKit's smart insert.
use unicode_segmentation::UnicodeSegmentation as _;

use crate::hid::keystroke;

/// The most characters one `type` call takes (#1420). Android presses a key every 5 ms after a
/// console round trip, so 10,000 characters took 50 s or more, past what an MCP client waits for a
/// reply; 5,000 keep a call near 25 s. Send longer text in several calls.
pub const MAX_TYPE_CHARS: usize = 5000;

/// Refuses `text` longer than [`MAX_TYPE_CHARS`] characters, naming the cap.
pub fn check_length(text: &str) -> Result<(), String> {
    let n = text.chars().count();
    if n > MAX_TYPE_CHARS {
        return Err(format!("`text` is {n} characters, over the {MAX_TYPE_CHARS} one `type` call takes: send it in several calls"));
    }
    Ok(())
}

/// A stretch of text and how it is entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Characters the key map types; entered as key events.
    Typed(String),
    /// Characters it can't; entered through the clipboard, as one paste.
    Pasted(String),
}

/// Splits `text` into alternating typed and pasted runs, in order. The unit is the extended
/// grapheme cluster (UAX #29), so a boundary never falls inside one: an "e" and a combining acute
/// after it (NFD text, as in macOS file names), a keycap ("1", U+FE0F, U+20E3), an emoji with a
/// skin tone or a ZWJ family are each pasted whole. A cluster is typed when [`keystroke`] has a
/// key for every character in it. Pasting is costly (a clipboard round trip), so a run of
/// untypeable clusters is one paste, and a typeable cluster between two untypeable ones stays
/// inside the paste (typing it would cost two more pastes), unless it is a control character,
/// which only a key event enters.
pub fn split_runs(text: &str) -> Vec<Run> {
    let (clusters, pasted) = classify(text);
    join(&clusters, &pasted)
}

/// [`split_runs`], with every word that holds a pasted cluster pasted whole (a word: a stretch of
/// clusters that hold an alphanumeric character, so "e" plus a combining mark or a keycap counts).
/// iOS text fields insert a space around a paste that lands inside a word (UIKit's smart insert:
/// "se" then a pasted "ñ" shows "se ñ"), so iOS pastes from word boundary to word boundary (#1121).
pub fn split_runs_by_word(text: &str) -> Vec<Run> {
    let (clusters, mut pasted) = classify(text);
    let in_word = |g: &str| g.chars().any(char::is_alphanumeric);
    let mut i = 0;
    while i < clusters.len() {
        if !in_word(clusters[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < clusters.len() && in_word(clusters[i]) {
            i += 1;
        }
        if pasted[start..i].contains(&true) {
            pasted[start..i].fill(true);
        }
    }
    join(&clusters, &pasted)
}

/// Android's split (#1410): text the US layout types whole is typed; text with any other
/// character is pasted whole, except its control keys (Return, Tab, Escape, Backspace), which
/// only a key event enters. A key typed just before a paste can land after it: Gboard commits a
/// hardware key's character to the field asynchronously, and the app pastes as soon as the Paste
/// key reaches it (API 36, Settings' search: `héllo wörld` split into keys and pastes came out
/// `héllo öwrld` in 2 of 10 runs, pasted whole in none of 10). A paste is finished when the next
/// key is sent, so keys after it are safe.
pub fn split_runs_whole(text: &str) -> Vec<Run> {
    let clusters: Vec<&str> = text.graphemes(true).collect();
    let typeable = |g: &str| g.chars().all(|c| keystroke(c).is_some());
    if clusters.iter().all(|g| typeable(g)) {
        return join(&clusters, &vec![false; clusters.len()]);
    }
    let pasted: Vec<bool> = clusters.iter().map(|g| !(typeable(g) && g.chars().any(char::is_control))).collect();
    join(&clusters, &pasted)
}

/// How many runs of `text` are pasted (split by word, as `type` does): each is one Cmd+V and
/// one settle wait.
pub fn pasted_runs(text: &str) -> usize {
    split_runs_by_word(text).iter().filter(|r| matches!(r, Run::Pasted(_))).count()
}

/// `text`'s grapheme clusters and whether each is pasted.
fn classify(text: &str) -> (Vec<&str>, Vec<bool>) {
    let clusters: Vec<&str> = text.graphemes(true).collect();
    let mut pasted: Vec<bool> = clusters.iter().map(|g| !g.chars().all(|c| keystroke(c).is_some())).collect();
    // Absorb a lone typeable cluster that sits between two pasted ones. Controls are clusters of
    // their own (GB4, GB5), so a control key is never absorbed.
    for i in 1..clusters.len().saturating_sub(1) {
        if !pasted[i] && pasted[i - 1] && pasted[i + 1] && !clusters[i].chars().any(char::is_control) {
            pasted[i] = true;
        }
    }
    (clusters, pasted)
}

/// Joins neighboring clusters entered the same way into runs.
fn join(clusters: &[&str], pasted: &[bool]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (g, &p) in clusters.iter().zip(pasted) {
        match runs.last_mut() {
            Some(Run::Pasted(s)) if p => s.push_str(g),
            Some(Run::Typed(s)) if !p => s.push_str(g),
            _ => runs.push(if p { Run::Pasted((*g).into()) } else { Run::Typed((*g).into()) }),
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

/// Why a clipboard that was set to `sent` but reads back `now` failed, by both lengths and the
/// character where the texts first differ, never either text: pasted text is often a secret (a
/// password typed into a field), and errors land in logs such as the MCP audit row (#1755).
pub fn readback_mismatch(sent: &str, now: &str) -> String {
    let at = sent.chars().zip(now.chars()).take_while(|(a, b)| a == b).count();
    format!(
        "the pasteboard holds {} characters ({} bytes) after setting it to {} characters ({} bytes); they first differ at character {at}",
        now.chars().count(),
        now.len(),
        sent.chars().count(),
        sent.len(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_text_over_the_cap_is_refused_naming_it() {
        assert_eq!(check_length(&"a".repeat(MAX_TYPE_CHARS)), Ok(()));
        // Characters, not bytes: 5,000 accented letters are 10,000 bytes and fit.
        assert_eq!(check_length(&"\u{e9}".repeat(MAX_TYPE_CHARS)), Ok(()));
        let err = check_length(&"a".repeat(MAX_TYPE_CHARS + 1)).expect_err("too long");
        assert!(err.contains("5001 characters") && err.contains("5000"), "{err}");
    }

    use super::*;

    #[test]
    fn a_readback_mismatch_says_lengths_and_where_never_the_text() {
        assert_eq!(
            readback_mismatch("\u{e9}", "\u{c3}\u{a9}"),
            "the pasteboard holds 2 characters (4 bytes) after setting it to 1 characters (2 bytes); they first differ at character 0"
        );
        let err = readback_mismatch("hunter2", "hunter");
        assert!(err.contains("differ at character 6") && !err.contains("hunter"), "{err}");
        let err = readback_mismatch("s3cr\u{e9}t", "s3crXt");
        assert!(err.contains("6 characters (7 bytes)") && err.contains("character 4") && !err.contains("s3cr"), "{err}");
        let long = readback_mismatch(&"x".repeat(1000), "");
        assert!(long.contains("0 characters") && long.contains("1000 characters") && !long.contains('x'), "{long}");
    }

    fn t(s: &str) -> Run {
        Run::Typed(s.into())
    }
    fn p(s: &str) -> Run {
        Run::Pasted(s.into())
    }

    #[test]
    fn each_pasted_run_counts_once() {
        assert_eq!(pasted_runs("abc"), 0);
        assert_eq!(pasted_runs("é"), 1);
        assert_eq!(pasted_runs("é a é"), 2);
        assert_eq!(pasted_runs("é😀"), 1, "a whole word is one paste");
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
    fn android_pastes_text_with_any_untypeable_character_whole_but_presses_control_keys() {
        assert_eq!(split_runs_whole("Hello, world!\n"), [t("Hello, world!\n")]);
        assert!(split_runs_whole("").is_empty());
        assert_eq!(split_runs_whole("h\u{e9}llo w\u{f6}rld"), [p("h\u{e9}llo w\u{f6}rld")]);
        assert_eq!(split_runs_whole("mixed ASCII then \u{fc}n\u{ef}c\u{f6}d\u{e9}"), [p("mixed ASCII then \u{fc}n\u{ef}c\u{f6}d\u{e9}")]);
        assert_eq!(split_runs_whole("emoji \u{1f600}\u{1f44d}\u{1f3fd}"), [p("emoji \u{1f600}\u{1f44d}\u{1f3fd}")]);
        assert_eq!(
            split_runs_whole("ol\u{e9}\nna\u{ef}ve\t\u{1b}x\r\n"),
            [p("ol\u{e9}"), t("\n"), p("na\u{ef}ve"), t("\t\u{1b}"), p("x"), t("\r\n")],
            "CR LF is one cluster, and every character of it has a key"
        );
        // A control character with no key is pasted like any other.
        assert_eq!(split_runs_whole("\u{e9}\u{7}"), [p("\u{e9}\u{7}")]);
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
    fn a_decomposed_accent_stays_with_its_letter() {
        // NFD (macOS file names): the e and U+0301 are one grapheme, pasted together with the word.
        assert_eq!(split_runs_by_word("cafe\u{301} ok"), [p("cafe\u{301}"), t(" ok")]);
        assert_eq!(split_runs("pate\u{301} ok"), [t("pat"), p("e\u{301}"), t(" ok")]);
        // A mark after a space or at the start is still pasted, never split from what it marks.
        assert_eq!(split_runs_by_word("a \u{301}b"), [t("a"), p(" \u{301}"), t("b")]);
    }

    #[test]
    fn a_keycap_is_one_paste() {
        let keycap = "1\u{fe0f}\u{20e3}";
        assert_eq!(split_runs_by_word(&format!("go {keycap} now")), [t("go "), p(keycap), t(" now")]);
        assert_eq!(split_runs_by_word(&format!("go{keycap}")), [p(&format!("go{keycap}"))]);
        assert_eq!(split_runs(&format!("x{keycap}")), [t("x"), p(keycap)]);
        // Text style (U+FE0E) too.
        assert_eq!(split_runs_by_word("#\u{fe0e}\u{20e3}"), [p("#\u{fe0e}\u{20e3}")]);
    }

    #[test]
    fn emoji_sequences_are_never_split() {
        let thumbs = "\u{1f44d}\u{1f3fd}";
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let flags = "\u{1f1fa}\u{1f1f8}\u{1f1ef}\u{1f1f5}";
        for e in [thumbs, family, flags, "\u{2764}\u{fe0f}"] {
            assert_eq!(split_runs_by_word(&format!("hi {e}!")), [t("hi "), p(e), t("!")], "{e}");
            assert_eq!(split_runs(&format!("hi {e}!")), [t("hi "), p(e), t("!")], "{e}");
        }
    }

    #[test]
    fn mixed_scripts_paste_the_whole_word() {
        assert_eq!(split_runs_by_word("abc\u{65e5}\u{672c} x"), [p("abc\u{65e5}\u{672c}"), t(" x")]);
        // Devanagari with a virama: the conjunct stays in one paste.
        assert_eq!(split_runs_by_word("ok \u{915}\u{94d}\u{937}"), [t("ok "), p("\u{915}\u{94d}\u{937}")]);
    }

    #[test]
    fn the_lane_s_device_text_splits_on_graphemes() {
        let text = "cafe\u{301} 1\u{fe0f}\u{20e3} \u{1f44d}\u{1f3fd} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        assert_eq!(split_runs_by_word(text), [p(text)], "every word is pasted and the spaces join them");
        assert_eq!(split_runs(text), [t(&text[..3]), p(&text[3..])], "the e and its accent are pasted");
    }

    #[test]
    fn crlf_is_typed() {
        assert_eq!(split_runs("a\r\nb"), [t("a\r\nb")]);
        assert_eq!(split_runs_by_word("\u{e9}\r\n\u{e9}"), [p("\u{e9}"), t("\r\n"), p("\u{e9}")]);
    }

    #[test]
    fn control_keys_stay_keys() {
        assert_eq!(split_runs_by_word("\u{65e5}\u{672c}\u{8}\u{8a9e}"), [p("\u{65e5}\u{672c}"), t("\u{8}"), p("\u{8a9e}")]);
        assert_eq!(split_runs_by_word("na\u{ef}ve\nok"), [p("na\u{ef}ve"), t("\nok")]);
    }
}
