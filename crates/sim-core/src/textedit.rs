//! Text editing from key presses (#1120): how `type` enters text (`mode`), and the chords behind
//! `clear` (Ctrl+A, Delete) and `select` (Shift with the arrow keys), and their Alt forms for a
//! keyboard with no Ctrl (Android before API 34, [`crate::goldfish::keyboard_has_ctrl`]). Pure:
//! callers send the key reports.
use crate::hid::{Direction, KEY_LEFT_SHIFT, KeyEvent};
use crate::paste::{self, Run};

const KEY_A: u32 = 0x04;
const KEY_DELETE: u32 = 0x4c;
const KEY_HOME: u32 = 0x4a;
const KEY_END: u32 = 0x4d;
const KEY_RIGHT: u32 = 0x4f;
const KEY_LEFT: u32 = 0x50;
const KEY_DOWN: u32 = 0x51;
const KEY_UP: u32 = 0x52;
const KEY_BACKSPACE: u32 = 0x2a;
const KEY_LEFT_CTRL: u32 = 0xe0;
const KEY_LEFT_ALT: u32 = 0xe2;
/// The most one `select` extends by: a runaway count would be thousands of key reports.
pub const MAX_SELECT_COUNT: u32 = 1000;

/// How `type` enters text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypeMode {
    /// Every character is a key press; a character with no US key is an error.
    Keys,
    /// All of it goes through the clipboard as one paste.
    Paste,
    /// Key presses for text the US layout covers whole; text with any other character is pasted
    /// whole but its control keys, which are pressed ([`paste::split_runs_whole`]).
    #[default]
    Auto,
}

impl TypeMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "keys" => Ok(Self::Keys),
            "paste" => Ok(Self::Paste),
            "auto" => Ok(Self::Auto),
            other => Err(format!("`mode` is keys, paste or auto, not {other:?}")),
        }
    }

    /// Whether `text` can be entered this way at all: `keys` needs a US key for every character.
    /// Callers check before an action that must not run when the text then fails (a clear).
    pub fn check(self, text: &str) -> Result<(), String> {
        match (self, text.chars().find(|&c| crate::hid::keystroke(c).is_none())) {
            (Self::Keys, Some(c)) => Err(format!("no key for {c:?} on the US layout")),
            _ => Ok(()),
        }
    }

    /// The runs `text` is entered as. `keys` keeps the text whole as one typed run (a character
    /// with no key fails when typed, before anything is sent), `paste` is one pasted run, `auto`
    /// is [`paste::split_runs_whole`].
    pub fn runs(self, text: &str) -> Vec<Run> {
        match self {
            _ if text.is_empty() => Vec::new(),
            Self::Keys => vec![Run::Typed(text.into())],
            Self::Paste => vec![Run::Pasted(text.into())],
            Self::Auto => paste::split_runs_whole(text),
        }
    }
}

/// What `select` extends the selection over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    /// The whole field (Ctrl+A).
    All,
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    /// To the start of the line (Shift+Home).
    LineStart,
    /// To the end of the line (Shift+End).
    LineEnd,
}

impl Extent {
    pub fn parse(s: &str) -> Result<Self, String> {
        Ok(match s {
            "all" => Self::All,
            "left" => Self::Left,
            "right" => Self::Right,
            "up" => Self::Up,
            "down" => Self::Down,
            "word_left" => Self::WordLeft,
            "word_right" => Self::WordRight,
            "line_start" => Self::LineStart,
            "line_end" => Self::LineEnd,
            other => {
                return Err(format!(
                    "`extent` is all, left, right, up, down, word_left, word_right, line_start or line_end, not {other:?}"
                ));
            }
        })
    }
}

fn tap(out: &mut Vec<KeyEvent>, usage: u32) {
    out.push(KeyEvent { usage, direction: Direction::Down });
    out.push(KeyEvent { usage, direction: Direction::Up });
}

/// The pause after each key stroke `type` sends to an Android guest (#1410). A burst of strokes
/// with no gap between them (one console session, written at once) loses whole stretches of
/// text on API 34 to 36 with Gboard: `mixed ASCII then ` came out as ` then `. Measured on
/// API 36 in Settings' search, 2026-12-01: strokes answered one at a time with no pause lost text
/// in 2 of 5 runs of a 64-character string, with a 3, 5 or 10 ms pause in none of 10 each. A
/// person types far slower than this.
pub const ANDROID_KEY_GAP: std::time::Duration = std::time::Duration::from_millis(5);

/// Android's KEYCODE_PASTE.
const KEYCODE_PASTE: u16 = 279;

/// The guest shell command that pastes into the focused field on Android: KEYCODE_PASTE, which
/// TextView (API 24+) and Compose's text fields take as a paste. It is injected by the input
/// manager, not sent by the virtio keyboard, for two reasons (#1410). API 31 to 33's keyboard
/// has no Ctrl or Paste key ([`crate::goldfish::keyboard_has_ctrl`]), so a Ctrl+V types `v`. And
/// `input` waits until the app has handled the key, so the clip has been read when it returns:
/// the next clip can't replace it first, and keys sent after it can't overtake it.
pub fn android_paste_command() -> String {
    format!("input keyevent {KEYCODE_PASTE}")
}

/// Empties the focused field: Ctrl+A then Delete, or with no Ctrl (`ctrl` false) the selection
/// [`select_events`] makes for `all` then Backspace.
pub fn clear_events(ctrl: bool) -> Vec<KeyEvent> {
    let mut out = select_events(Extent::All, 1, ctrl).unwrap_or_default();
    tap(&mut out, if ctrl { KEY_DELETE } else { KEY_BACKSPACE });
    out
}

/// The key reports that extend the selection by `count` steps of `extent` (`count` is ignored
/// for `All`, `LineStart` and `LineEnd`, and clamped to `1..=MAX_SELECT_COUNT`). Modifiers are
/// held across the repeats and released last.
///
/// `ctrl` false is a keyboard with no Ctrl (#1410), where the Alt forms TextView and Compose both
/// take stand in: `all` is Alt+Down (the end of the text) then Shift+Alt+Up (select to its
/// start), and the line ends are Shift+Alt+Left and Right, since that keyboard's Home and End
/// codes are the Home button and End Call. Word steps need Ctrl and have no stand-in: an error.
pub fn select_events(extent: Extent, count: u32, ctrl: bool) -> Result<Vec<KeyEvent>, String> {
    let count = count.clamp(1, MAX_SELECT_COUNT);
    let mut out = Vec::new();
    let (mods, key, repeat): (&[u32], u32, u32) = match (extent, ctrl) {
        (Extent::All, true) => (&[KEY_LEFT_CTRL], KEY_A, 1),
        (Extent::All, false) => {
            out.push(KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Down });
            tap(&mut out, KEY_DOWN);
            out.push(KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Up });
            (&[KEY_LEFT_SHIFT, KEY_LEFT_ALT], KEY_UP, 1)
        }
        (Extent::Left, _) => (&[KEY_LEFT_SHIFT], KEY_LEFT, count),
        (Extent::Right, _) => (&[KEY_LEFT_SHIFT], KEY_RIGHT, count),
        (Extent::Up, _) => (&[KEY_LEFT_SHIFT], KEY_UP, count),
        (Extent::Down, _) => (&[KEY_LEFT_SHIFT], KEY_DOWN, count),
        (Extent::WordLeft, true) => (&[KEY_LEFT_CTRL, KEY_LEFT_SHIFT], KEY_LEFT, count),
        (Extent::WordRight, true) => (&[KEY_LEFT_CTRL, KEY_LEFT_SHIFT], KEY_RIGHT, count),
        (Extent::WordLeft | Extent::WordRight, false) => {
            return Err("selecting by word needs Ctrl, which this device's keyboard doesn't map (Android before API 34); select left or right by characters".into());
        }
        (Extent::LineStart, true) => (&[KEY_LEFT_SHIFT], KEY_HOME, 1),
        (Extent::LineEnd, true) => (&[KEY_LEFT_SHIFT], KEY_END, 1),
        (Extent::LineStart, false) => (&[KEY_LEFT_SHIFT, KEY_LEFT_ALT], KEY_LEFT, 1),
        (Extent::LineEnd, false) => (&[KEY_LEFT_SHIFT, KEY_LEFT_ALT], KEY_RIGHT, 1),
    };
    out.extend(mods.iter().map(|&usage| KeyEvent { usage, direction: Direction::Down }));
    for _ in 0..repeat {
        tap(&mut out, key);
    }
    out.extend(mods.iter().rev().map(|&usage| KeyEvent { usage, direction: Direction::Up }));
    Ok(out)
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
    fn shape(events: &[KeyEvent]) -> Vec<(u32, bool)> {
        events.iter().map(|e| (e.usage, e.direction == Direction::Down)).collect()
    }

    #[test]
    fn modes_parse_and_reject_the_unknown() {
        assert_eq!(TypeMode::parse("keys"), Ok(TypeMode::Keys));
        assert_eq!(TypeMode::parse("paste"), Ok(TypeMode::Paste));
        assert_eq!(TypeMode::parse("auto"), Ok(TypeMode::Auto));
        assert_eq!(TypeMode::default(), TypeMode::Auto);
        assert!(TypeMode::parse("ime").expect_err("unknown").contains("keys, paste or auto"));
    }

    #[test]
    fn keys_and_paste_do_not_split_and_auto_splits_at_control_keys() {
        assert_eq!(TypeMode::Keys.runs("na\u{ef}ve"), [t("na\u{ef}ve")]);
        assert_eq!(TypeMode::Paste.runs("abc\n"), [p("abc\n")]);
        assert_eq!(TypeMode::Auto.runs("na\u{ef}ve\n"), [p("na\u{ef}ve"), t("\n")], "whole, but Return is a key");
        assert_eq!(TypeMode::Auto.runs("abc"), [t("abc")]);
        for mode in [TypeMode::Keys, TypeMode::Paste, TypeMode::Auto] {
            assert!(mode.runs("").is_empty());
        }
    }

    #[test]
    fn keys_mode_checks_for_a_key_per_character() {
        assert_eq!(TypeMode::Keys.check("Hi!\n"), Ok(()));
        assert!(TypeMode::Keys.check("a\u{e9}").expect_err("no key").contains("no key for"));
        assert_eq!(TypeMode::Paste.check("a\u{e9}"), Ok(()));
        assert_eq!(TypeMode::Auto.check("a\u{e9}"), Ok(()));
    }

    #[test]
    fn clear_is_ctrl_a_then_delete() {
        assert_eq!(
            shape(&clear_events(true)),
            [(KEY_LEFT_CTRL, true), (KEY_A, true), (KEY_A, false), (KEY_LEFT_CTRL, false), (KEY_DELETE, true), (KEY_DELETE, false)]
        );
    }

    #[test]
    fn select_holds_shift_across_the_repeats() {
        assert_eq!(
            shape(&select_events(Extent::Right, 2, true).expect("right")),
            [(KEY_LEFT_SHIFT, true), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_LEFT_SHIFT, false)]
        );
    }

    #[test]
    fn word_and_line_extents_and_clamped_counts() {
        let word = shape(&select_events(Extent::WordLeft, 1, true).expect("word"));
        assert_eq!(word.first(), Some(&(KEY_LEFT_CTRL, true)));
        assert_eq!(word.last(), Some(&(KEY_LEFT_CTRL, false)), "modifiers release in reverse");
        assert_eq!(select_events(Extent::LineEnd, 7, true).expect("line").len(), 4, "a line extent ignores the count");
        assert_eq!(select_events(Extent::Left, 0, true).expect("left").len(), 4, "a zero count is one step");
        assert_eq!(select_events(Extent::Left, 1_000_000, true).expect("left").len(), 2 * MAX_SELECT_COUNT as usize + 2);
        assert!(Extent::parse("sideways").expect_err("unknown").contains("word_left"));
        assert_eq!(Extent::parse("line_start"), Ok(Extent::LineStart));
    }

    #[test]
    fn without_ctrl_clear_and_select_use_alt() {
        let (sh, alt) = (KEY_LEFT_SHIFT, KEY_LEFT_ALT);
        let all = [
            (alt, true),
            (KEY_DOWN, true),
            (KEY_DOWN, false),
            (alt, false),
            (sh, true),
            (alt, true),
            (KEY_UP, true),
            (KEY_UP, false),
            (alt, false),
            (sh, false),
        ];
        assert_eq!(shape(&select_events(Extent::All, 1, false).expect("all")), all);
        let clear = shape(&clear_events(false));
        assert_eq!(clear[..all.len()], all);
        assert_eq!(clear[all.len()..], [(KEY_BACKSPACE, true), (KEY_BACKSPACE, false)], "Backspace: Delete isn't in qwerty.kl");
        // Home and End would press the Home button and End Call.
        let line = shape(&select_events(Extent::LineStart, 1, false).expect("line start"));
        assert_eq!(line, [(sh, true), (alt, true), (KEY_LEFT, true), (KEY_LEFT, false), (alt, false), (sh, false)]);
        assert_eq!(shape(&select_events(Extent::LineEnd, 1, false).expect("line end"))[2], (KEY_RIGHT, true));
        for e in [Extent::LineStart, Extent::LineEnd, Extent::All, Extent::Left, Extent::Up] {
            let events = select_events(e, 3, false).expect("no Ctrl needed");
            assert!(events.iter().all(|k| k.usage != KEY_LEFT_CTRL && k.usage != KEY_HOME && k.usage != KEY_END), "{e:?}");
        }
        for e in [Extent::WordLeft, Extent::WordRight] {
            assert!(select_events(e, 1, false).expect_err("no Ctrl").contains("needs Ctrl"));
        }
        assert_eq!(select_events(Extent::Right, 2, false), select_events(Extent::Right, 2, true), "Shift alone is the same");
    }

    #[test]
    fn android_pastes_with_keycode_paste() {
        assert_eq!(android_paste_command(), "input keyevent 279");
    }
}
