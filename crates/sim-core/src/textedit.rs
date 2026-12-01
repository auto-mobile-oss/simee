//! Text editing from key presses (#1120): how `type` enters text (`mode`), and the chords behind
//! `clear` (Ctrl+A, Delete) and `select` (Shift with the arrow keys). Pure: callers send the
//! key reports.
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
const KEY_LEFT_CTRL: u32 = 0xe0;
/// The most one `select` extends by: a runaway count would be thousands of key reports.
pub const MAX_SELECT_COUNT: u32 = 1000;

/// How `type` enters text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypeMode {
    /// Every character is a key press; a character with no US key is an error.
    Keys,
    /// All of it goes through the clipboard as one paste.
    Paste,
    /// Key presses for what the US layout covers, a paste for the rest.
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
    /// with no key fails when typed, before anything is sent), `paste` is one pasted run.
    pub fn runs(self, text: &str) -> Vec<Run> {
        match self {
            _ if text.is_empty() => Vec::new(),
            Self::Keys => vec![Run::Typed(text.into())],
            Self::Paste => vec![Run::Pasted(text.into())],
            Self::Auto => paste::split_runs(text),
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

/// Ctrl+A then Delete: empties the focused field.
pub fn clear_events() -> Vec<KeyEvent> {
    let mut out = select_events(Extent::All, 1);
    tap(&mut out, KEY_DELETE);
    out
}

/// The key reports that extend the selection by `count` steps of `extent` (`count` is ignored
/// for `All`, `LineStart` and `LineEnd`, and clamped to `1..=MAX_SELECT_COUNT`). Modifiers are
/// held across the repeats and released last.
pub fn select_events(extent: Extent, count: u32) -> Vec<KeyEvent> {
    let count = count.clamp(1, MAX_SELECT_COUNT);
    let (ctrl, shift, key, repeat) = match extent {
        Extent::All => (true, false, KEY_A, 1),
        Extent::Left => (false, true, KEY_LEFT, count),
        Extent::Right => (false, true, KEY_RIGHT, count),
        Extent::Up => (false, true, KEY_UP, count),
        Extent::Down => (false, true, KEY_DOWN, count),
        Extent::WordLeft => (true, true, KEY_LEFT, count),
        Extent::WordRight => (true, true, KEY_RIGHT, count),
        Extent::LineStart => (false, true, KEY_HOME, 1),
        Extent::LineEnd => (false, true, KEY_END, 1),
    };
    let mut out = Vec::new();
    let held: Vec<u32> = [ctrl.then_some(KEY_LEFT_CTRL), shift.then_some(KEY_LEFT_SHIFT)].into_iter().flatten().collect();
    out.extend(held.iter().map(|&usage| KeyEvent { usage, direction: Direction::Down }));
    for _ in 0..repeat {
        tap(&mut out, key);
    }
    out.extend(held.iter().rev().map(|&usage| KeyEvent { usage, direction: Direction::Up }));
    out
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
    fn keys_and_paste_do_not_split_and_auto_does() {
        assert_eq!(TypeMode::Keys.runs("na\u{ef}ve"), [t("na\u{ef}ve")]);
        assert_eq!(TypeMode::Paste.runs("abc\n"), [p("abc\n")]);
        assert_eq!(TypeMode::Auto.runs("na\u{ef}ve"), [t("na"), p("\u{ef}"), t("ve")]);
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
            shape(&clear_events()),
            [(KEY_LEFT_CTRL, true), (KEY_A, true), (KEY_A, false), (KEY_LEFT_CTRL, false), (KEY_DELETE, true), (KEY_DELETE, false)]
        );
    }

    #[test]
    fn select_holds_shift_across_the_repeats() {
        assert_eq!(
            shape(&select_events(Extent::Right, 2)),
            [(KEY_LEFT_SHIFT, true), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_LEFT_SHIFT, false)]
        );
    }

    #[test]
    fn word_and_line_extents_and_clamped_counts() {
        let word = shape(&select_events(Extent::WordLeft, 1));
        assert_eq!(word.first(), Some(&(KEY_LEFT_CTRL, true)));
        assert_eq!(word.last(), Some(&(KEY_LEFT_CTRL, false)), "modifiers release in reverse");
        assert_eq!(select_events(Extent::LineEnd, 7).len(), 4, "a line extent ignores the count");
        assert_eq!(select_events(Extent::Left, 0).len(), 4, "a zero count is one step");
        assert_eq!(select_events(Extent::Left, 1_000_000).len(), 2 * MAX_SELECT_COUNT as usize + 2);
        assert!(Extent::parse("sideways").expect_err("unknown").contains("word_left"));
        assert_eq!(Extent::parse("line_start"), Ok(Extent::LineStart));
    }
}
