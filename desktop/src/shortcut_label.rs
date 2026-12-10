//! Shortcuts per host (#2015, docs/design/desktop-windows.md "Keyboard"): each one spelled once
//! in Rune's chord syntax ("mod+shift+p"), matched and drawn for the host. macOS draws glyphs in
//! simee's order (`⌘⌥⇧`, "⌘⇧P"); Windows spells words ("Ctrl+Shift+P"). Linux keeps today's
//! glyphs and chords, as the design keeps macOS's look there. simee draws the labels itself
//! rather than with `rune::Shortcut::menu_keycaps`, whose words follow the build target, not a
//! host a test names.
//!
//! The chords that differ on Windows avoid Ctrl+Alt, which is AltGr there: Ctrl+Alt+L types ł on
//! a Polish layout, Ctrl+Alt+E € on most European ones.

use rune::{Chord, KeyEvent, KeyPlatform, Tx};

use crate::host_terms::Host;

/// One shortcut: its Rune spelling on macOS (and Linux) and on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub mac: &'static str,
    pub windows: &'static str,
}

impl Shortcut {
    /// The same chord on every host: "mod" is ⌘ on macOS, Ctrl elsewhere.
    pub const fn new(spelling: &'static str) -> Self {
        Shortcut { mac: spelling, windows: spelling }
    }

    /// Another chord on Windows.
    pub const fn on_windows(self, windows: &'static str) -> Self {
        Shortcut { mac: self.mac, windows }
    }

    /// Its spelling on `h`.
    pub const fn spelling_on(self, h: Host) -> &'static str {
        match h {
            Host::Windows => self.windows,
            Host::Macos | Host::Linux => self.mac,
        }
    }

    /// Its spelling here: the user's when they rebound it ([`crate::shortcuts::bound`]).
    pub fn spelling(self) -> &'static str {
        crate::shortcuts::bound(self).unwrap_or_else(|| self.spelling_on(host()))
    }

    /// What it says in the window being drawn ([`shown`]): "⌘⇧P", "Ctrl+Shift+P", or the user's
    /// chord when they rebound it.
    pub fn label(self) -> String {
        match crate::shortcuts::bound(self) {
            Some(c) => label_on(shown(), c),
            None => self.label_on(shown()),
        }
    }

    pub fn label_on(self, h: Host) -> String {
        label_on(h, self.spelling_on(h))
    }

    /// Whether `k` is this shortcut here.
    pub fn matches(self, k: &KeyEvent) -> bool {
        matches(self.spelling(), k)
    }
}

/// The palette (#1157).
pub const PALETTE: Shortcut = Shortcut::new("mod+shift+p");
/// Record or stop.
pub const RECORD: Shortcut = Shortcut::new("mod+shift+r");
/// Pop the selected device out, or back in.
pub const POP_OUT: Shortcut = Shortcut::new("mod+shift+o");
/// The Settings window.
pub const SETTINGS: Shortcut = Shortcut::new("mod+comma");
/// Run the Database pane's query.
pub const RUN_QUERY: Shortcut = Shortcut::new("mod+enter");
/// Split the focused pane right, and below.
pub const SPLIT_RIGHT: Shortcut = Shortcut::new("mod+d");
pub const SPLIT_DOWN: Shortcut = Shortcut::new("mod+shift+d");
/// Close the focused split pane: Ctrl+Shift+W on Windows, as Windows Terminal closes a pane.
pub const CLOSE_PANE: Shortcut = Shortcut::new("mod+alt+w").on_windows("mod+shift+w");
/// The 3D view, and its camera's keys while it shows.
pub const VIEW3D: Shortcut = Shortcut::new("mod+3");
pub const FACE_ON: Shortcut = Shortcut::new("mod+0");
pub const FLIP: Shortcut = Shortcut::new("mod+f");
/// The device list's search.
pub const SEARCH: Shortcut = Shortcut::new("mod+k");
/// Closing a pop-out: bound on Windows only, where a document window closes with Ctrl+W.
pub const CLOSE_WINDOW: Shortcut = Shortcut::new("mod+w");
/// A screenshot of the stage's device.
pub const SCREENSHOT: Shortcut = Shortcut::new("mod+s");

/// Focusing the split pane toward `arrow` ("left", "right", "up", "down"): ⌘⌥ and the arrow on
/// macOS, Alt and the arrow on Windows, as Windows Terminal moves pane focus.
pub fn focus_pane(arrow: &str) -> String {
    focus_pane_on(host(), arrow)
}

pub fn focus_pane_on(h: Host, arrow: &str) -> String {
    by_host_on(h, format!("mod+alt+{arrow}"), format!("alt+{arrow}"))
}

/// Swapping the focused split pane with the one toward `arrow`: ⌘⌥⇧ on macOS, Alt+Shift on
/// Windows.
pub fn swap_pane(arrow: &str) -> String {
    swap_pane_on(host(), arrow)
}

pub fn swap_pane_on(h: Host, arrow: &str) -> String {
    by_host_on(h, format!("mod+alt+shift+{arrow}"), format!("alt+shift+{arrow}"))
}

/// The sidebar pane at `digit`'s place: ⌘⌥1 on macOS, Alt+1 on Windows.
pub fn sidebar_pane(digit: char) -> String {
    sidebar_pane_on(host(), digit)
}

pub fn sidebar_pane_on(h: Host, digit: char) -> String {
    by_host_on(h, format!("mod+alt+{digit}"), format!("alt+{digit}"))
}

/// A View menu toggle as `h` spells it: ⌘⌥ and the macOS letter; Ctrl+Shift and `windows` on Windows.
pub fn view_toggle_on(h: Host, mac: char, windows: char) -> String {
    by_host_on(h, format!("mod+alt+{mac}"), format!("mod+shift+{windows}"))
}

fn by_host_on(h: Host, mac: String, windows: String) -> String {
    if h == Host::Windows { windows } else { mac }
}

#[cfg(test)]
thread_local! {
    static TEST_HOST: std::cell::Cell<Option<Host>> = const { std::cell::Cell::new(None) };
}

/// The host whose chords and labels apply: this build's. Unit tests see macOS's chord table on
/// every build, as most of them press and read macOS's chords: on a Windows build they see
/// Linux's, which is macOS's table with Ctrl as the primary key, as Windows reports it. A test
/// picks a host on its thread with `as_host`; `tests/shortcut_scripts.rs` drives the built
/// binary with its host's own.
#[cfg(not(test))]
pub fn host() -> Host {
    crate::host_terms::HOST
}

#[cfg(test)]
pub fn host() -> Host {
    let build = if crate::host_terms::HOST == Host::Windows { Host::Linux } else { crate::host_terms::HOST };
    TEST_HOST.with(std::cell::Cell::get).unwrap_or(build)
}

/// Makes this thread's chords and labels `h`'s until the guard drops.
#[cfg(test)]
pub fn as_host(h: Host) -> impl Drop {
    struct Restore(Option<Host>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_HOST.with(|c| c.set(self.0));
        }
    }
    Restore(TEST_HOST.with(|c| c.replace(Some(h))))
}

/// The host the window being drawn is for, which labels and words follow: the one a scene
/// emulates (`State::settings_ui.frame`, a pop-out's `frame`), else [`host`]. Matching a key press
/// stays with [`host`], the build's own.
pub fn shown() -> Host {
    crate::window_frame::host()
}

/// Rune's conventions for `h`.
pub const fn platform(h: Host) -> KeyPlatform {
    match h {
        Host::Macos => KeyPlatform::Mac,
        Host::Windows => KeyPlatform::Windows,
        Host::Linux => KeyPlatform::Linux,
    }
}

/// Whether `c` holds Ctrl and Alt on `h`: on Windows that is AltGr, which types (ł, €), so no
/// shortcut there may use it.
pub fn is_altgr_on(h: Host, c: &Chord) -> bool {
    use rune::ChordMod;
    let mods = c.mods_on(platform(h));
    h == Host::Windows && mods.iter().any(|m| matches!(m, ChordMod::Primary | ChordMod::Ctrl)) && mods.contains(&ChordMod::Alt)
}

fn chord(spelling: &str) -> Chord {
    Chord::parse(spelling).unwrap_or_else(|e| panic!("shortcut {spelling:?}: {e}"))
}

/// Whether `k` is `spelling` here.
pub fn matches(spelling: &str, k: &KeyEvent) -> bool {
    chord(spelling).matches_on(k, platform(host()))
}

/// [`matches()`], following the user's layout ([`Chord::matches_tx`]).
pub fn matches_tx(spelling: &str, k: &KeyEvent, tx: &Tx) -> bool {
    chord(spelling).matches_tx_on(k, tx, platform(host()))
}

/// `spelling` drawn for the window being drawn ([`shown`]).
pub fn label(spelling: &str) -> String {
    label_on(shown(), spelling)
}

/// A modifier as `h` writes it alone: "⌘" or "Ctrl" for "mod", "⇧" or "Shift".
pub fn modifier_on(h: Host, name: &str) -> &'static str {
    let mac = h != Host::Windows;
    match (name, mac) {
        ("mod" | "primary", true) => "⌘",
        ("mod" | "primary" | "ctrl" | "control", false) => "Ctrl",
        ("ctrl" | "control", true) => "⌃",
        ("alt" | "option" | "opt", true) => "⌥",
        ("alt" | "option" | "opt", false) => "Alt",
        ("shift", true) => "⇧",
        ("shift", false) => "Shift",
        (_, true) => "⌘",
        (_, false) => "Win",
    }
}

/// `spelling` ("mod+alt+s", "alt+left", "mod+comma") drawn for `h`: "⌘⌥S" with macOS's glyphs
/// in simee's order (⌃⌘⌥⇧), "Ctrl+Alt+S" in Windows' (Ctrl, Alt, Shift, Win). "enter" draws ↩
/// on macOS; "return" draws the word Return there, for a hint that names the key; both are
/// Enter on Windows.
pub fn label_on(h: Host, spelling: &str) -> String {
    let parts: Vec<&str> = spelling.split('+').map(str::trim).collect();
    let (key, mods) = parts.split_last().map(|(k, m)| (*k, m)).unwrap_or(("", &[]));
    let mac = h != Host::Windows;
    let named = |names: &[&str]| mods.iter().any(|m| names.contains(&m.to_ascii_lowercase().as_str()));
    let order: [&[&str]; 5] = if mac {
        [
            &["ctrl", "control"],
            &["mod", "primary"],
            &["alt", "option", "opt"],
            &["shift"],
            &["super", "cmd", "command", "meta", "win", "logo"],
        ]
    } else {
        [
            &["mod", "primary", "ctrl", "control"],
            &["alt", "option", "opt"],
            &["shift"],
            &["super", "cmd", "command", "meta", "win", "logo"],
            &[],
        ]
    };
    let mut words: Vec<String> = Vec::new();
    for names in order.iter().filter(|n| !n.is_empty()) {
        if named(names) && !(mac && names[0] == "super" && named(&["mod", "primary"])) {
            let w = modifier_on(h, names[0]).to_owned();
            if !words.contains(&w) {
                words.push(w);
            }
        }
    }
    words.push(key_on(h, key));
    words.join(if mac { "" } else { "+" })
}

/// A chord's key as `h` draws it.
fn key_on(h: Host, key: &str) -> String {
    let mac = h != Host::Windows;
    let lower = key.to_ascii_lowercase();
    let word = match (lower.as_str(), mac) {
        ("enter", true) => "↩",
        ("return", true) => "Return",
        ("enter" | "return", false) => "Enter",
        ("left", true) => "←",
        ("right", true) => "→",
        ("up", true) => "↑",
        ("down", true) => "↓",
        ("left", false) => "Left",
        ("right", false) => "Right",
        ("up", false) => "Up",
        ("down", false) => "Down",
        ("tab", true) => "⇥",
        ("tab", false) => "Tab",
        ("escape" | "esc", true) => "⎋",
        ("escape" | "esc", false) => "Esc",
        ("comma", _) => ",",
        ("space", _) => "Space",
        ("contextmenu" | "menu", _) => "Menu",
        _ => "",
    };
    if !word.is_empty() {
        return word.to_owned();
    }
    if let Some(n) = lower.strip_prefix('f').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return format!("F{n}");
    }
    key.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The glyphs only macOS draws.
    pub const MAC_GLYPHS: [char; 6] = ['⌘', '⌥', '⇧', '⌃', '↩', '⎋'];

    #[test]
    fn labels_follow_the_host() {
        assert_eq!(PALETTE.label_on(Host::Macos), "⌘⇧P");
        assert_eq!(PALETTE.label_on(Host::Windows), "Ctrl+Shift+P");
        assert_eq!(label_on(Host::Macos, "mod+alt+s"), "⌘⌥S");
        assert_eq!(label_on(Host::Macos, "mod+alt+shift+right"), "⌘⌥⇧→");
        assert_eq!(label_on(Host::Windows, "alt+shift+right"), "Alt+Shift+Right");
        assert_eq!(SETTINGS.label_on(Host::Macos), "⌘,");
        assert_eq!(SETTINGS.label_on(Host::Windows), "Ctrl+,");
        assert_eq!(RUN_QUERY.label_on(Host::Macos), "⌘↩");
        assert_eq!(RUN_QUERY.label_on(Host::Windows), "Ctrl+Enter");
        assert_eq!(label_on(Host::Macos, "alt+return"), "⌥Return");
        assert_eq!(label_on(Host::Windows, "alt+return"), "Alt+Enter");
        assert_eq!(label_on(Host::Windows, "f11"), "F11");
        assert_eq!(label_on(Host::Windows, "shift+f10"), "Shift+F10");
        // Linux keeps today's look.
        assert_eq!(PALETTE.label_on(Host::Linux), "⌘⇧P");
    }

    #[test]
    fn windows_has_no_ctrl_alt_chord() {
        let _h = as_host(Host::Windows);
        let mut all: Vec<String> =
            [PALETTE, RECORD, POP_OUT, SETTINGS, RUN_QUERY, SPLIT_RIGHT, SPLIT_DOWN, CLOSE_PANE, VIEW3D, FACE_ON, FLIP, SEARCH, SCREENSHOT]
                .iter()
                .map(|s| s.spelling().to_owned())
                .collect();
        for a in ["left", "right", "up", "down"] {
            all.extend([focus_pane(a), swap_pane(a)]);
        }
        all.extend(('1'..='9').map(sidebar_pane));
        for spelling in &all {
            assert!(!is_altgr_on(Host::Windows, &chord(spelling)), "{spelling} is Ctrl+Alt on Windows, which AltGr types");
            assert!(!label_on(Host::Windows, spelling).contains(MAC_GLYPHS), "{spelling}");
        }
    }

    #[test]
    fn chords_match_the_host() {
        use rune::{Key, Mods};
        let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
        let cmd_alt = Mods { cmd: true, alt: true, ..Mods::default() };
        let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
        let alt = Mods { alt: true, ..Mods::default() };
        {
            let _h = as_host(Host::Macos);
            assert!(CLOSE_PANE.matches(&ev(Key::Command('w'), cmd_alt)));
            assert!(!CLOSE_PANE.matches(&ev(Key::Command('w'), cmd_shift)));
            assert!(matches(&focus_pane("left"), &ev(Key::Left, cmd_alt)));
        }
        let _h = as_host(Host::Windows);
        assert!(CLOSE_PANE.matches(&ev(Key::Command('w'), cmd_shift)));
        assert!(!CLOSE_PANE.matches(&ev(Key::Command('w'), cmd_alt)), "Ctrl+Alt+W is AltGr's");
        assert!(matches(&focus_pane("left"), &ev(Key::Left, alt)));
        assert!(!matches(&focus_pane("left"), &ev(Key::Left, cmd_alt)));
        assert!(matches(&sidebar_pane('2'), &ev(Key::Text("2".into()), alt)));
    }

    /// Test-only copies of macOS's text, which other files' tests compare as constants
    /// (`view.rs`, `popout.rs`): the window draws `scene::on()` and `vision_nav::look_help()`
    /// instead. Not a place for a new glyph.
    const PENDING: [(&str, &str); 3] =
        [("scene/mod.rs", "pub const ON: &str"), ("scene/mod.rs", "⌘1 ⌘2 ⌘4 ⌘5"), ("vision_nav.rs", "Without it, hold ⌘")];

    /// No string literal outside this module and tests carries a macOS glyph: a new one is drawn
    /// with this module's labels, so a Windows build never shows ⌘, ⌥ or ⇧. Comments and test
    /// code may name chords as macOS writes them.
    #[test]
    fn no_hard_coded_glyph_in_a_visible_string() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") || name == "shortcut_label.rs" {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("source");
                let rel = path.strip_prefix(&src).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                let lines: Vec<&str> = text.lines().collect();
                for n in glyph_lines(&text) {
                    let line = lines.get(n - 1).copied().unwrap_or_default();
                    if !PENDING.iter().any(|(f, needle)| rel == *f && line.contains(needle)) {
                        found.push(format!("{rel}:{n}: {}", line.trim()));
                    }
                }
            }
        }
        assert!(found.is_empty(), "draw these with shortcut_label:\n{}", found.join("\n"));
    }

    /// The lines (from 1) where a macOS glyph sits inside a string literal of `text`, up to its
    /// `#[cfg(test)] mod tests`. Skips comments and char literals; follows strings across lines
    /// and raw strings.
    fn glyph_lines(text: &str) -> Vec<usize> {
        let end = text.find("#[cfg(test)]\nmod tests").unwrap_or(text.len());
        let c: Vec<char> = text[..end].chars().collect();
        let (mut out, mut line, mut i) = (Vec::new(), 1, 0);
        // Inside a string: the number of #s that end it, None for a plain string.
        let mut in_str: Option<Option<usize>> = None;
        while i < c.len() {
            let ch = c[i];
            if ch == '\n' {
                line += 1;
            }
            match in_str {
                Some(hashes) => {
                    if MAC_GLYPHS.contains(&ch) && out.last() != Some(&line) {
                        out.push(line);
                    }
                    match (ch, hashes) {
                        ('\\', None) => {
                            i += 1;
                            if c.get(i) == Some(&'\n') {
                                line += 1;
                            }
                        }
                        ('"', None) => in_str = None,
                        ('"', Some(h)) if c[i + 1..].iter().take(h).filter(|x| **x == '#').count() == h => {
                            in_str = None;
                            i += h;
                        }
                        _ => {}
                    }
                }
                None if ch == '/' && c.get(i + 1) == Some(&'/') => {
                    while i < c.len() && c[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                None if ch == '"' => in_str = Some(None),
                None if ch == 'r'
                    && matches!(c.get(i + 1), Some('#' | '"'))
                    && !c.get(i.wrapping_sub(1)).is_some_and(|p| p.is_alphanumeric() || *p == '_') =>
                {
                    let h = c[i + 1..].iter().take_while(|x| **x == '#').count();
                    if c.get(i + 1 + h) == Some(&'"') {
                        in_str = Some(Some(h));
                        i += 1 + h;
                    }
                }
                // A char literal: 'x' or '\x'; a lifetime has no closing quote.
                None if ch == '\'' => {
                    if c.get(i + 1) == Some(&'\\') {
                        i += 3;
                    } else if c.get(i + 2) == Some(&'\'') {
                        i += 2;
                    }
                }
                None => {}
            }
            i += 1;
        }
        out
    }

    /// The 3D view's and the headset's status lines (#2015): macOS's text unchanged, Windows'
    /// with no glyph and the keys it presses.
    #[test]
    fn status_hints_follow_the_host() {
        {
            let _h = as_host(Host::Macos);
            assert_eq!(crate::scene::on(), crate::scene::ON);
            assert_eq!(crate::vision_nav::look_help(), crate::vision_nav::LOOK_HELP);
            assert_eq!(crate::vision_nav::mouse_look_hint(), "Hold ⌘ and move the mouse to look around");
        }
        let _h = as_host(Host::Windows);
        let hints = [crate::scene::on(), crate::vision_nav::look_help(), crate::vision_nav::mouse_look_hint()];
        for hint in &hints {
            assert!(!hint.contains(MAC_GLYPHS), "{hint}");
        }
        for want in
            ["Shift-drag to pan", "Ctrl+0 face on", "Ctrl+1 Ctrl+2 Ctrl+4 Ctrl+5 3/4", "Ctrl+F flip", "Ctrl+[ Ctrl+] turn", "Alt-drag"]
        {
            assert!(hints[0].contains(want), "{want}: {}", hints[0]);
        }
        assert!(hints[1].ends_with("hold Ctrl and move the mouse to look"), "{}", hints[1]);
        assert_eq!(hints[2], "Hold Ctrl and move the mouse to look around");
    }

    #[test]
    fn the_scan_sees_strings_not_comments() {
        assert_eq!(glyph_lines("    label: \"Pop back in (⌘⇧O)\".into(),"), [1]);
        assert!(glyph_lines("    // ⌘⌥S shows the sidebar").is_empty());
        assert!(glyph_lines("    let x = 1; // \"⌘⌥S\"").is_empty());
        assert_eq!(glyph_lines("    format!(\"{} \\\"x\\\" ⌥\", a)"), [1]);
        assert_eq!(glyph_lines("let a = '\"';\nlet b = \"one \\\n  ⌘ two\";"), [3], "a string across lines");
        assert_eq!(glyph_lines("let a = r#\"x \" ⇧\"#; let b = \"\";"), [1]);
        assert!(glyph_lines("fn f<'a>(x: &'a str) {} // ⌘").is_empty());
        assert!(glyph_lines("#[cfg(test)]\nmod tests { const X: &str = \"⌘\"; }").is_empty());
    }
}
