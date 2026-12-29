//! Keys under the stock emulator (#5656). Its console answers `OK` to `event send EV_KEY` and passes
//! no key on to an image with `VirtioInput` (37.2.13, API 30 and 36), so what simee's `emu` gets as
//! key events goes there as the guest's own `input` commands: a key press as `input keyevent`, one
//! with modifiers held as `input keycombination` (from [`CHORD_API`]), and text as
//! `input text`. Injected keys have a Ctrl on every API level, unlike emu's keyboard
//! ([`crate::goldfish::keyboard_has_ctrl`]). Pure: the caller runs the commands.

use crate::hid::{Direction, KeyEvent, keystroke, linux_keycode, no_key_message};
use crate::keys;

/// The first API level whose `input keycombination` presses a chord: API 31's types Ctrl+A's `a`
/// (docs/android.md), API 30's `input` has no such command. 32 wasn't tried and counts as 31.
pub const CHORD_API: u32 = 33;

/// Android's ALT, SHIFT, CTRL and META keys, left and right.
const MODIFIERS: [u16; 8] = [57, 58, 59, 60, 113, 114, 117, 118];

/// The Android keycode a HID usage's key has on emu's keyboard, so a key means the same on both.
pub fn keycode(usage: u32) -> Result<u16, String> {
    linux_keycode(usage).and_then(keys::scancode_keycode).ok_or_else(|| format!("HID usage {usage:#x} has no Android key"))
}

/// Commands in order, with neighboring single presses in one `input keyevent`.
#[derive(Default)]
struct Script {
    lines: Vec<String>,
    presses: Vec<u16>,
}

impl Script {
    fn press(&mut self, code: u16) {
        self.presses.push(code);
    }

    fn line(&mut self, line: String) {
        self.flush();
        self.lines.push(line);
    }

    fn flush(&mut self) {
        if !self.presses.is_empty() {
            let line = keys::keyevents_command(&std::mem::take(&mut self.presses));
            self.lines.push(line);
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.flush();
        self.lines
    }
}

/// The commands that press `events`: every key with the modifiers held around it. A modifier
/// released without a key is pressed by itself.
pub fn events(events: &[KeyEvent]) -> Result<Vec<String>, String> {
    let mut out = Script::default();
    // The modifiers down now, and whether a key was pressed with each.
    let mut held: Vec<(u16, bool)> = Vec::new();
    for e in events {
        let code = keycode(e.usage)?;
        let down = e.direction == Direction::Down;
        if MODIFIERS.contains(&code) {
            if down {
                held.push((code, false));
            } else if let Some(i) = held.iter().position(|(c, _)| *c == code)
                && !held.remove(i).1
            {
                out.press(code);
            }
        } else if down {
            if held.is_empty() {
                out.press(code);
            } else {
                held.iter_mut().for_each(|h| h.1 = true);
                let combination: Vec<u16> = held.iter().map(|h| h.0).chain([code]).collect();
                out.line(keys::stock_command(&combination, false, None));
            }
        }
    }
    Ok(out.finish())
}

/// The commands that type `text`: printable ASCII as `input text`, control keys (Return, Tab,
/// Escape, Backspace) as key presses. A character with no US key is an error, as when it is typed
/// on emu's keyboard.
pub fn text(text: &str) -> Result<Vec<String>, String> {
    let mut out = Script::default();
    let mut run = String::new();
    for (i, c) in text.chars().enumerate() {
        let stroke = keystroke(c).ok_or_else(|| no_key_message(i + 1))?;
        if (' '..='~').contains(&c) {
            run.push(c);
        } else {
            type_run(&mut out, &mut run);
            out.press(keycode(stroke.usage)?);
        }
    }
    type_run(&mut out, &mut run);
    Ok(out.finish())
}

fn type_run(out: &mut Script, run: &mut String) {
    for chunk in sim_a11y::uiautomator_wire::text_chunks(&std::mem::take(run)) {
        out.line(format!("input text {}", sim_a11y::uiautomator_wire::quote(&chunk)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::textedit::{Extent, clear_events, select_events};

    #[test]
    fn chords_are_combinations_and_plain_keys_are_presses() {
        assert_eq!(events(&clear_events(true)), Ok(vec!["input keycombination 113 29".into(), "input keyevent 112".into()]));
        let left = select_events(Extent::Left, 2, true).expect("left");
        assert_eq!(events(&left), Ok(vec!["input keycombination 59 21".into(); 2]), "Shift stays held for both");
        let word = select_events(Extent::WordLeft, 1, true).expect("word");
        let line = events(&word).expect("word");
        assert!(line.len() == 1 && line[0].ends_with(" 21") && line[0].contains("113") && line[0].contains("59"), "{line:?}");
        let tap = |usage| [Direction::Down, Direction::Up].map(|direction| KeyEvent { usage, direction });
        assert_eq!(events(&[tap(0x28), tap(0x2a)].concat()), Ok(vec!["input keyevent 66 67".into()]), "one command for both");
        assert_eq!(events(&tap(0xe1)), Ok(vec!["input keyevent 59".into()]), "Shift alone");
        assert_eq!(events(&[]), Ok(vec![]));
        assert!(events(&tap(0xffff)).expect_err("no such key").contains("0xffff"));
    }

    #[test]
    fn text_is_quoted_and_control_keys_are_pressed() {
        assert_eq!(text("it's 5%s $HOME `x`"), Ok(vec![r"input text 'it'\''s 5%'".into(), "input text 's $HOME `x`'".into()]));
        assert_eq!(text("a\n\n\tb"), Ok(vec!["input text 'a'".into(), "input keyevent 66 66 61".into(), "input text 'b'".into()]));
        assert_eq!(text(""), Ok(vec![]));
        assert_eq!(text("a\u{e9}"), Err(no_key_message(2)));
    }

    /// Every key a US keyboard types has a keycode, the one emu's keyboard gives it.
    #[test]
    fn every_typed_key_has_a_keycode() {
        for c in (' '..='~').chain(['\n', '\t', '\u{8}', '\u{1b}']) {
            let usage = keystroke(c).expect("a US key").usage;
            let code = keycode(usage).unwrap_or_else(|e| panic!("{c:?}: {e}"));
            assert!(keys::scancode(code).is_some(), "{c:?}: {code}");
        }
        assert_eq!((keycode(0x28), keycode(0x04), keycode(0x2a)), (Ok(66), Ok(29), Ok(67)));
    }
}
