//! Maps host keyboard events to device HID usages and window shortcuts.

use rune::{Key, KeyEvent};
use sim_core::hid::{KEY_RETURN, KeyStroke, keystroke};

/// What a host key press does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// Type these strokes on the device keyboard.
    Strokes(Vec<KeyStroke>),
    /// ⌘⇧H: home button.
    Home,
    /// ⌘L: lock button.
    Lock,
    /// ⌘S: save a screenshot.
    Screenshot,
    /// Not handled; let the window use it.
    Ignore,
}

/// A named key, with shift when the host holds it: Shift+arrow extends a selection, Shift+Tab goes back.
fn named(usage: u32, shift: bool) -> KeyAction {
    KeyAction::Strokes(vec![KeyStroke { usage, shift }])
}

/// Whether this press is ⌘V: the host's clipboard text is typed on the device ([`paste_strokes`]).
pub fn is_paste(event: &KeyEvent) -> bool {
    event.key == Key::Command('v') && !event.mods.alt && !event.mods.shift
}

/// The strokes that type pasted text: every character the US layout has a key for (a newline is
/// Return), the rest skipped.
pub fn paste_strokes(text: &str) -> Vec<KeyStroke> {
    text.chars().filter_map(keystroke).collect()
}

/// Maps one host key press.
pub fn map(event: &KeyEvent) -> KeyAction {
    match &event.key {
        // ⌘⌥ chords are the window's (⌘⌥S, ⌘⌥I: the panes), not the device's.
        Key::Command(_) if event.mods.alt => KeyAction::Ignore,
        Key::Command(c) => match (c, event.mods.shift) {
            ('h', true) => KeyAction::Home,
            ('l', false) => KeyAction::Lock,
            ('s', false) => KeyAction::Screenshot,
            _ => KeyAction::Ignore,
        },
        Key::Text(text) => {
            let strokes: Vec<KeyStroke> = text.chars().filter_map(keystroke).collect();
            if strokes.is_empty() { KeyAction::Ignore } else { KeyAction::Strokes(strokes) }
        }
        Key::Enter => named(KEY_RETURN, event.mods.shift),
        Key::Backspace => named(0x2a, event.mods.shift),
        Key::Tab => named(0x2b, event.mods.shift),
        Key::Escape => named(0x29, event.mods.shift),
        Key::Delete => named(0x4c, event.mods.shift),
        Key::Right => named(0x4f, event.mods.shift),
        Key::Left => named(0x50, event.mods.shift),
        Key::Down => named(0x51, event.mods.shift),
        Key::Up => named(0x52, event.mods.shift),
        Key::Home => named(0x4a, event.mods.shift),
        Key::End => named(0x4d, event.mods.shift),
        Key::PageUp => named(0x4b, event.mods.shift),
        Key::PageDown => named(0x4e, event.mods.shift),
        _ => KeyAction::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    fn ev(key: Key, shift: bool) -> KeyEvent {
        let mut e = KeyEvent::from(key);
        e.mods = Mods { shift, ..Mods::default() };
        e
    }

    #[test]
    fn text_becomes_strokes_with_shift() {
        assert_eq!(
            map(&ev(Key::Text("aB".into()), false)),
            KeyAction::Strokes(vec![KeyStroke { usage: 0x04, shift: false }, KeyStroke { usage: 0x05, shift: true }])
        );
    }

    /// #1959: the keys the issue lists, as an Android field takes them: the number row and the
    /// numpad (both arrive as digit text), every printable key, and the editing keys, with
    /// shift kept on the named ones so Shift+arrows select.
    #[test]
    fn host_keys_become_the_strokes_an_android_field_takes() {
        let text = |t: &str| match map(&ev(Key::Text(t.into()), false)) {
            KeyAction::Strokes(s) => s,
            other => panic!("{t:?}: {other:?}"),
        };
        let codes = |strokes: Vec<KeyStroke>| {
            strokes.iter().map(|s| (sim_core::hid::linux_keycode(s.usage).expect("keycode"), s.shift)).collect::<Vec<_>>()
        };
        let digits: Vec<_> = "9235552418".chars().map(|c| text(&c.to_string())).collect();
        assert!(digits.iter().all(|s| s.len() == 1 && !s[0].shift));
        assert_eq!(codes(digits.concat()), [10, 3, 4, 6, 6, 6, 3, 5, 2, 9].map(|c| (c, false)));
        let hello: Vec<_> = "hello, World!".chars().map(|c| text(&c.to_string())).collect();
        assert_eq!(hello.iter().filter(|s| s[0].shift).count(), 2, "W and ! need shift");
        assert_eq!(codes(hello.concat())[5], (51, false), "the comma is plain");
        assert_eq!(map(&ev(Key::Backspace, false)), named(0x2a, false));
        assert_eq!(map(&ev(Key::Tab, true)), named(0x2b, true), "Shift+Tab");
        assert_eq!(map(&ev(Key::Left, true)), named(0x50, true), "Shift+← selects");
        assert_eq!(map(&ev(Key::Enter, false)), named(KEY_RETURN, false));
    }

    #[test]
    fn command_v_is_a_paste_and_types_what_has_a_key() {
        assert!(is_paste(&ev(Key::Command('v'), false)));
        assert!(!is_paste(&ev(Key::Command('v'), true)));
        assert!(!is_paste(&ev(Key::Command('c'), false)));
        let typed: Vec<u32> = paste_strokes("a1\né").iter().map(|s| s.usage).collect();
        assert_eq!(typed, [0x04, 0x1e, KEY_RETURN], "é has no US key");
    }

    #[test]
    fn named_keys_and_shortcuts() {
        assert_eq!(map(&ev(Key::Enter, false)), named(KEY_RETURN, false));
        assert_eq!(map(&ev(Key::Left, false)), named(0x50, false));
        assert_eq!(map(&ev(Key::Command('h'), true)), KeyAction::Home);
        assert_eq!(map(&ev(Key::Command('h'), false)), KeyAction::Ignore);
        assert_eq!(map(&ev(Key::Command('l'), false)), KeyAction::Lock);
        assert_eq!(map(&ev(Key::Command('s'), false)), KeyAction::Screenshot);
        let mut cmd_alt_s = ev(Key::Command('s'), false);
        cmd_alt_s.mods.alt = true;
        assert_eq!(map(&cmd_alt_s), KeyAction::Ignore, "⌘⌥S is the window's");
        assert_eq!(map(&ev(Key::Text("é".into()), false)), KeyAction::Ignore);
    }
}

#[cfg(test)]
mod label_tests {
    #[test]
    fn runtime_labels() {
        assert_eq!(crate::view::runtime_label("com.apple.CoreSimulator.SimRuntime.iOS-26-5"), "iOS 26.5");
        assert_eq!(crate::view::runtime_label("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), "iOS 27.2 (iPhone19.4)");
        assert_eq!(crate::view::runtime_label("weird"), "weird");
        assert_eq!(crate::view::runtime_label("system-images;android-36;google_apis;arm64-v8a"), "Android 36 · google_apis");
    }
}
