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

/// [`map`] for an Android device, which also takes the host's Shift on a named key: Shift+arrow
/// extends a selection, Shift+Tab goes back. iOS keeps [`map`]'s plain keys.
pub fn map_android(event: &KeyEvent) -> KeyAction {
    match map(event) {
        KeyAction::Strokes(mut strokes) if !matches!(event.key, Key::Text(_)) => {
            strokes.iter_mut().for_each(|s| s.shift = event.mods.shift);
            KeyAction::Strokes(strokes)
        }
        action => action,
    }
}

/// Whether this press is ⌘V: the host's clipboard is typed on the Android device.
pub fn is_paste(event: &KeyEvent) -> bool {
    event.key == Key::Command('v') && !event.mods.alt && !event.mods.shift
}

/// Where the keyboard focus is when a key reaches a handler that may pass it to the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyFocus {
    /// No control has focus (the window just opened on a device, or a click left nothing focused).
    Nothing,
    /// The shown device's own row in the device list: where the click that picked it leaves focus.
    SelectedRow,
    /// A text field that takes typing.
    Text,
    /// Any other control.
    Other,
}

/// Whether a key goes on to the shown device from where the focus is (#1959): with nothing
/// focused, or from the row of the device picked in the list, typing reaches the device without a
/// click on its screen first. A text field and other controls keep their keys, ⌘ chords stay the
/// window's, Tab with nothing focused starts focus navigation, and on the row Tab, the arrows,
/// Home, End and the page keys still move through the list.
pub fn reaches_device(event: &KeyEvent, focus: KeyFocus) -> bool {
    if event.mods.cmd || matches!(event.key, Key::Command(_)) {
        return false;
    }
    match focus {
        KeyFocus::Nothing => event.key != Key::Tab,
        KeyFocus::SelectedRow => !matches!(
            event.key,
            Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown
        ),
        KeyFocus::Text | KeyFocus::Other => false,
    }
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
        Key::Enter => named(KEY_RETURN, false),
        Key::Backspace => named(0x2a, false),
        Key::Tab => named(0x2b, false),
        Key::Escape => named(0x29, false),
        Key::Delete => named(0x4c, false),
        Key::Right => named(0x4f, false),
        Key::Left => named(0x50, false),
        Key::Down => named(0x51, false),
        Key::Up => named(0x52, false),
        Key::Home => named(0x4a, false),
        Key::End => named(0x4d, false),
        Key::PageUp => named(0x4b, false),
        Key::PageDown => named(0x4e, false),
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
        assert_eq!(map_android(&ev(Key::Backspace, false)), named(0x2a, false));
        assert_eq!(map_android(&ev(Key::Tab, true)), named(0x2b, true), "Shift+Tab");
        assert_eq!(map_android(&ev(Key::Left, true)), named(0x50, true), "Shift+← selects");
        assert_eq!(map_android(&ev(Key::Enter, false)), named(KEY_RETURN, false));
        assert_eq!(map_android(&ev(Key::Text("A".into()), true)), map(&ev(Key::Text("A".into()), true)), "text keeps its own shift");
        // iOS's mapping is unchanged: its named keys never carry the host's Shift.
        assert_eq!(map(&ev(Key::Left, true)), named(0x50, false));
    }

    /// #1959: keys reach the device with nothing focused or from the picked device's row (Space
    /// and Return too, which the row would otherwise take); a text field, another control, ⌘
    /// chords, an unfocused Tab and the row's list navigation keep theirs.
    #[test]
    fn keys_reach_the_device_from_its_row_or_no_focus() {
        let digit = ev(Key::Text("9".into()), false);
        assert!(reaches_device(&digit, KeyFocus::Nothing));
        assert!(reaches_device(&digit, KeyFocus::SelectedRow));
        assert!(!reaches_device(&digit, KeyFocus::Text), "the search field keeps its typing");
        assert!(!reaches_device(&digit, KeyFocus::Other));
        for key in [Key::Text(" ".into()), Key::Enter, Key::Backspace, Key::Escape] {
            assert!(reaches_device(&ev(key.clone(), false), KeyFocus::SelectedRow), "{key:?} from the row");
        }
        for key in [Key::Up, Key::Down, Key::Tab, Key::Home, Key::PageDown] {
            assert!(!reaches_device(&ev(key.clone(), false), KeyFocus::SelectedRow), "{key:?} moves through the list");
        }
        assert!(reaches_device(&ev(Key::Left, true), KeyFocus::Nothing));
        assert!(!reaches_device(&ev(Key::Tab, false), KeyFocus::Nothing), "Tab starts focus navigation");
        assert!(!reaches_device(&ev(Key::Command('v'), false), KeyFocus::SelectedRow), "⌘ chords are the window's");
        let mut cmd_space = ev(Key::Text(" ".into()), false);
        cmd_space.mods.cmd = true;
        assert!(!reaches_device(&cmd_space, KeyFocus::Nothing));
    }

    #[test]
    fn command_v_is_a_paste() {
        assert!(is_paste(&ev(Key::Command('v'), false)));
        assert!(!is_paste(&ev(Key::Command('v'), true)));
        assert!(!is_paste(&ev(Key::Command('c'), false)));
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
