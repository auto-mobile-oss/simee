//! Android keycodes (`android.view.KeyEvent`'s `KEYCODE_*`) for `key {android_keycode}` (#2437):
//! names to numbers and back, combinations (`CTRL+C`, `META+A`) parsed into the keys pressed in
//! order, the stock path's `adb shell input` command, and the native path's Linux scan codes: the
//! keys emu's `qwerty2` keyboard has, as the guest's `qwerty2.kl` maps them.

use std::time::Duration;

/// How long a long press holds its keys down when `hold_ms` doesn't say: past Android's long
/// press timeout (`ViewConfiguration`, 400 ms on API 33 and later, 500 ms before) with margin.
pub const LONG_PRESS_HOLD: Duration = Duration::from_millis(1000);

/// How long a plain press holds its keys on the native path (the HID `key` method's 15 ms).
pub const PRESS_HOLD: Duration = Duration::from_millis(15);

/// The most keys one call presses at once.
pub const MAX_KEYS: usize = 8;

/// The longest hold a call takes.
pub const MAX_HOLD: Duration = Duration::from_secs(60);

/// The keycodes whose names don't follow one of [`RANGES`]' patterns, as `KeyEvent` names them
/// without the `KEYCODE_` prefix (API 36).
const NAMED: &[(&str, u16)] = &[
    ("UNKNOWN", 0),
    ("SOFT_LEFT", 1),
    ("SOFT_RIGHT", 2),
    ("HOME", 3),
    ("BACK", 4),
    ("CALL", 5),
    ("ENDCALL", 6),
    ("STAR", 17),
    ("POUND", 18),
    ("DPAD_UP", 19),
    ("DPAD_DOWN", 20),
    ("DPAD_LEFT", 21),
    ("DPAD_RIGHT", 22),
    ("DPAD_CENTER", 23),
    ("VOLUME_UP", 24),
    ("VOLUME_DOWN", 25),
    ("POWER", 26),
    ("CAMERA", 27),
    ("CLEAR", 28),
    ("COMMA", 55),
    ("PERIOD", 56),
    ("ALT_LEFT", 57),
    ("ALT_RIGHT", 58),
    ("SHIFT_LEFT", 59),
    ("SHIFT_RIGHT", 60),
    ("TAB", 61),
    ("SPACE", 62),
    ("SYM", 63),
    ("EXPLORER", 64),
    ("ENVELOPE", 65),
    ("ENTER", 66),
    ("DEL", 67),
    ("GRAVE", 68),
    ("MINUS", 69),
    ("EQUALS", 70),
    ("LEFT_BRACKET", 71),
    ("RIGHT_BRACKET", 72),
    ("BACKSLASH", 73),
    ("SEMICOLON", 74),
    ("APOSTROPHE", 75),
    ("SLASH", 76),
    ("AT", 77),
    ("NUM", 78),
    ("HEADSETHOOK", 79),
    ("FOCUS", 80),
    ("PLUS", 81),
    ("MENU", 82),
    ("NOTIFICATION", 83),
    ("SEARCH", 84),
    ("MEDIA_PLAY_PAUSE", 85),
    ("MEDIA_STOP", 86),
    ("MEDIA_NEXT", 87),
    ("MEDIA_PREVIOUS", 88),
    ("MEDIA_REWIND", 89),
    ("MEDIA_FAST_FORWARD", 90),
    ("MUTE", 91),
    ("PAGE_UP", 92),
    ("PAGE_DOWN", 93),
    ("PICTSYMBOLS", 94),
    ("SWITCH_CHARSET", 95),
    ("BUTTON_A", 96),
    ("BUTTON_B", 97),
    ("BUTTON_C", 98),
    ("BUTTON_X", 99),
    ("BUTTON_Y", 100),
    ("BUTTON_Z", 101),
    ("BUTTON_L1", 102),
    ("BUTTON_R1", 103),
    ("BUTTON_L2", 104),
    ("BUTTON_R2", 105),
    ("BUTTON_THUMBL", 106),
    ("BUTTON_THUMBR", 107),
    ("BUTTON_START", 108),
    ("BUTTON_SELECT", 109),
    ("BUTTON_MODE", 110),
    ("ESCAPE", 111),
    ("FORWARD_DEL", 112),
    ("CTRL_LEFT", 113),
    ("CTRL_RIGHT", 114),
    ("CAPS_LOCK", 115),
    ("SCROLL_LOCK", 116),
    ("META_LEFT", 117),
    ("META_RIGHT", 118),
    ("FUNCTION", 119),
    ("SYSRQ", 120),
    ("BREAK", 121),
    ("MOVE_HOME", 122),
    ("MOVE_END", 123),
    ("INSERT", 124),
    ("FORWARD", 125),
    ("MEDIA_PLAY", 126),
    ("MEDIA_PAUSE", 127),
    ("MEDIA_CLOSE", 128),
    ("MEDIA_EJECT", 129),
    ("MEDIA_RECORD", 130),
    ("NUM_LOCK", 143),
    ("NUMPAD_DIVIDE", 154),
    ("NUMPAD_MULTIPLY", 155),
    ("NUMPAD_SUBTRACT", 156),
    ("NUMPAD_ADD", 157),
    ("NUMPAD_DOT", 158),
    ("NUMPAD_COMMA", 159),
    ("NUMPAD_ENTER", 160),
    ("NUMPAD_EQUALS", 161),
    ("NUMPAD_LEFT_PAREN", 162),
    ("NUMPAD_RIGHT_PAREN", 163),
    ("VOLUME_MUTE", 164),
    ("INFO", 165),
    ("CHANNEL_UP", 166),
    ("CHANNEL_DOWN", 167),
    ("ZOOM_IN", 168),
    ("ZOOM_OUT", 169),
    ("TV", 170),
    ("WINDOW", 171),
    ("GUIDE", 172),
    ("DVR", 173),
    ("BOOKMARK", 174),
    ("CAPTIONS", 175),
    ("SETTINGS", 176),
    ("TV_POWER", 177),
    ("TV_INPUT", 178),
    ("STB_POWER", 179),
    ("STB_INPUT", 180),
    ("AVR_POWER", 181),
    ("AVR_INPUT", 182),
    ("PROG_RED", 183),
    ("PROG_GREEN", 184),
    ("PROG_YELLOW", 185),
    ("PROG_BLUE", 186),
    ("APP_SWITCH", 187),
    ("LANGUAGE_SWITCH", 204),
    ("MANNER_MODE", 205),
    ("3D_MODE", 206),
    ("CONTACTS", 207),
    ("CALENDAR", 208),
    ("MUSIC", 209),
    ("CALCULATOR", 210),
    ("ZENKAKU_HANKAKU", 211),
    ("EISU", 212),
    ("MUHENKAN", 213),
    ("HENKAN", 214),
    ("KATAKANA_HIRAGANA", 215),
    ("YEN", 216),
    ("RO", 217),
    ("KANA", 218),
    ("ASSIST", 219),
    ("BRIGHTNESS_DOWN", 220),
    ("BRIGHTNESS_UP", 221),
    ("MEDIA_AUDIO_TRACK", 222),
    ("SLEEP", 223),
    ("WAKEUP", 224),
    ("PAIRING", 225),
    ("MEDIA_TOP_MENU", 226),
    ("11", 227),
    ("12", 228),
    ("LAST_CHANNEL", 229),
    ("TV_DATA_SERVICE", 230),
    ("VOICE_ASSIST", 231),
    ("TV_RADIO_SERVICE", 232),
    ("TV_TELETEXT", 233),
    ("TV_NUMBER_ENTRY", 234),
    ("TV_TERRESTRIAL_ANALOG", 235),
    ("TV_TERRESTRIAL_DIGITAL", 236),
    ("TV_SATELLITE", 237),
    ("TV_SATELLITE_BS", 238),
    ("TV_SATELLITE_CS", 239),
    ("TV_SATELLITE_SERVICE", 240),
    ("TV_NETWORK", 241),
    ("TV_ANTENNA_CABLE", 242),
    ("TV_INPUT_HDMI_1", 243),
    ("TV_INPUT_HDMI_2", 244),
    ("TV_INPUT_HDMI_3", 245),
    ("TV_INPUT_HDMI_4", 246),
    ("TV_INPUT_COMPOSITE_1", 247),
    ("TV_INPUT_COMPOSITE_2", 248),
    ("TV_INPUT_COMPONENT_1", 249),
    ("TV_INPUT_COMPONENT_2", 250),
    ("TV_INPUT_VGA_1", 251),
    ("TV_AUDIO_DESCRIPTION", 252),
    ("TV_AUDIO_DESCRIPTION_MIX_UP", 253),
    ("TV_AUDIO_DESCRIPTION_MIX_DOWN", 254),
    ("TV_ZOOM_MODE", 255),
    ("TV_CONTENTS_MENU", 256),
    ("TV_MEDIA_CONTEXT_MENU", 257),
    ("TV_TIMER_PROGRAMMING", 258),
    ("HELP", 259),
    ("NAVIGATE_PREVIOUS", 260),
    ("NAVIGATE_NEXT", 261),
    ("NAVIGATE_IN", 262),
    ("NAVIGATE_OUT", 263),
    ("STEM_PRIMARY", 264),
    ("STEM_1", 265),
    ("STEM_2", 266),
    ("STEM_3", 267),
    ("DPAD_UP_LEFT", 268),
    ("DPAD_DOWN_LEFT", 269),
    ("DPAD_UP_RIGHT", 270),
    ("DPAD_DOWN_RIGHT", 271),
    ("MEDIA_SKIP_FORWARD", 272),
    ("MEDIA_SKIP_BACKWARD", 273),
    ("MEDIA_STEP_FORWARD", 274),
    ("MEDIA_STEP_BACKWARD", 275),
    ("SOFT_SLEEP", 276),
    ("CUT", 277),
    ("COPY", 278),
    ("PASTE", 279),
    ("SYSTEM_NAVIGATION_UP", 280),
    ("SYSTEM_NAVIGATION_DOWN", 281),
    ("SYSTEM_NAVIGATION_LEFT", 282),
    ("SYSTEM_NAVIGATION_RIGHT", 283),
    ("ALL_APPS", 284),
    ("REFRESH", 285),
    ("THUMBS_UP", 286),
    ("THUMBS_DOWN", 287),
    ("PROFILE_SWITCH", 288),
    ("KEYBOARD_BACKLIGHT_DOWN", 305),
    ("KEYBOARD_BACKLIGHT_UP", 306),
    ("KEYBOARD_BACKLIGHT_TOGGLE", 307),
    ("STYLUS_BUTTON_PRIMARY", 308),
    ("STYLUS_BUTTON_SECONDARY", 309),
    ("STYLUS_BUTTON_TERTIARY", 310),
    ("STYLUS_BUTTON_TAIL", 311),
    ("RECENT_APPS", 312),
    ("MACRO_1", 313),
    ("MACRO_2", 314),
    ("MACRO_3", 315),
    ("MACRO_4", 316),
    ("EMOJI_PICKER", 317),
    ("SCREENSHOT", 318),
];

/// Numbered runs of keycodes: (prefix, first number, last number, first keycode). `0`..`9` are
/// KEYCODE_0..9; the letters are handled apart.
const RANGES: &[(&str, u16, u16, u16)] = &[
    ("", 0, 9, 7),
    ("F", 1, 12, 131),
    ("NUMPAD_", 0, 9, 144),
    ("BUTTON_", 1, 16, 188),
    ("VIDEO_APP_", 1, 8, 289),
    ("FEATURED_APP_", 1, 4, 297),
    ("DEMO_APP_", 1, 4, 301),
];

/// The highest keycode [`name`] knows (`KEYCODE_SCREENSHOT`, API 35); a higher number is still
/// sent as it is.
pub const LAST_NAMED: u16 = 318;

/// Short modifier names a combination takes, and the key each presses (the left one).
const MODIFIERS: &[(&str, u16)] = &[("CTRL", 113), ("CONTROL", 113), ("ALT", 57), ("SHIFT", 59), ("META", 117), ("FN", 119), ("SYM", 63)];

/// The guest's `/vendor/usr/keylayout/qwerty2.kl` (read on an API 36 google_apis image), as
/// (Linux scan code, Android keycode name) in the file's order. emu's keyboard is stock's
/// `qwerty2`, so this is the layout every API 34+ image applies to its keys; before API 34 the
/// image's `qwerty2.idc` picks `qwerty.kl` (`goldfish::keyboard_has_ctrl`). It maps no META,
/// WAKEUP, BRIGHTNESS or PAGE_UP key: those go by the stock path.
const QWERTY2_KL: &[(u16, &str)] = &[
    (399, "GRAVE"),
    (2, "1"),
    (3, "2"),
    (4, "3"),
    (5, "4"),
    (6, "5"),
    (7, "6"),
    (8, "7"),
    (9, "8"),
    (10, "9"),
    (11, "0"),
    (158, "BACK"),
    (230, "SOFT_RIGHT"),
    (60, "SOFT_LEFT"),
    (107, "ENDCALL"),
    (62, "ENDCALL"),
    (229, "MENU"),
    (139, "MENU"),
    (59, "MENU"),
    (127, "SEARCH"),
    (217, "SEARCH"),
    (228, "POUND"),
    (227, "STAR"),
    (231, "CALL"),
    (61, "CALL"),
    (232, "DPAD_CENTER"),
    (108, "DPAD_DOWN"),
    (103, "DPAD_UP"),
    (102, "HOME"),
    (105, "DPAD_LEFT"),
    (106, "DPAD_RIGHT"),
    (115, "VOLUME_UP"),
    (114, "VOLUME_DOWN"),
    (116, "POWER"),
    (212, "CAMERA"),
    (16, "Q"),
    (17, "W"),
    (18, "E"),
    (19, "R"),
    (20, "T"),
    (21, "Y"),
    (22, "U"),
    (23, "I"),
    (24, "O"),
    (25, "P"),
    (26, "LEFT_BRACKET"),
    (27, "RIGHT_BRACKET"),
    (43, "BACKSLASH"),
    (30, "A"),
    (31, "S"),
    (32, "D"),
    (33, "F"),
    (34, "G"),
    (35, "H"),
    (36, "J"),
    (37, "K"),
    (38, "L"),
    (39, "SEMICOLON"),
    (40, "APOSTROPHE"),
    (14, "DEL"),
    (44, "Z"),
    (45, "X"),
    (46, "C"),
    (47, "V"),
    (48, "B"),
    (49, "N"),
    (50, "M"),
    (51, "COMMA"),
    (52, "PERIOD"),
    (53, "SLASH"),
    (28, "ENTER"),
    (56, "ALT_LEFT"),
    (100, "ALT_RIGHT"),
    (42, "SHIFT_LEFT"),
    (54, "SHIFT_RIGHT"),
    (29, "CTRL_LEFT"),
    (97, "CTRL_RIGHT"),
    (15, "TAB"),
    (57, "SPACE"),
    (150, "EXPLORER"),
    (155, "ENVELOPE"),
    (58, "CAPS_LOCK"),
    (12, "MINUS"),
    (13, "EQUALS"),
    (215, "AT"),
    (1, "BACK"),
    (68, "MENU"),
    (580, "APP_SWITCH"),
    (160, "MEDIA_CLOSE"),
    (161, "MEDIA_EJECT"),
    (163, "MEDIA_NEXT"),
    (164, "MEDIA_PLAY_PAUSE"),
    (165, "MEDIA_PREVIOUS"),
    (166, "MEDIA_STOP"),
    (167, "MEDIA_RECORD"),
    (168, "MEDIA_REWIND"),
    (142, "SLEEP"),
    (581, "STEM_PRIMARY"),
    (582, "STEM_1"),
    (583, "STEM_2"),
    (584, "STEM_3"),
    (585, "ASSIST"),
    (137, "CUT"),
    (133, "COPY"),
    (135, "PASTE"),
    (111, "FORWARD_DEL"),
    (452, "MOVE_HOME"),
    (453, "MOVE_END"),
];

/// The keycode named `name` (`KEYCODE_HOME`, `home` or `3`; case and the `KEYCODE_` prefix
/// don't matter). A number is taken as it is, up to `u16::MAX`.
pub fn keycode(name: &str) -> Result<u16, String> {
    let upper = name.trim().to_ascii_uppercase();
    let found = match upper.strip_prefix("KEYCODE_") {
        // `KEYCODE_1` is the 1 key (8); a bare `1` is keycode 1.
        Some(bare) => lookup(bare),
        None => upper.parse::<u16>().ok().or_else(|| lookup(&upper)),
    };
    found.ok_or_else(|| format!("`{name}` isn't an Android keycode (KEYCODE_* name, without the prefix if you like, or a number)"))
}

fn lookup(bare: &str) -> Option<u16> {
    if let Some((_, code)) = NAMED.iter().find(|(n, _)| *n == bare) {
        return Some(*code);
    }
    if let [c] = bare.as_bytes()
        && c.is_ascii_uppercase()
    {
        return Some(29 + u16::from(c - b'A'));
    }
    RANGES.iter().find_map(|(prefix, first, last, base)| {
        let n: u16 = bare.strip_prefix(prefix)?.parse().ok()?;
        (*first..=*last).contains(&n).then(|| base + (n - first))
    })
}

/// `KEYCODE_<name>` for `code`, if it has one this table knows.
pub fn name(code: u16) -> Option<String> {
    if let Some((n, _)) = NAMED.iter().find(|(_, c)| *c == code) {
        return Some(format!("KEYCODE_{n}"));
    }
    if (29..=54).contains(&code) {
        return Some(format!("KEYCODE_{}", char::from(b'A' + (code - 29) as u8)));
    }
    RANGES.iter().find_map(|(prefix, first, last, base)| {
        let n = code.checked_sub(*base)? + first;
        (n <= *last).then(|| format!("KEYCODE_{prefix}{n}"))
    })
}

/// The keys a test plan's `sendKeys` names, with their HID keyboard usages (page 7); a letter or a
/// digit names itself ([`plan_usage`], [`plan_key`]).
const PLAN_KEYS: [(&str, u32); 10] = [
    ("enter", 0x28),
    ("escape", 0x29),
    ("backspace", 0x2a),
    ("tab", 0x2b),
    ("space", 0x2c),
    ("delete", 0x4c),
    ("arrow_right", 0x4f),
    ("arrow_left", 0x50),
    ("arrow_down", 0x51),
    ("arrow_up", 0x52),
];

/// The HID usage of the key a plan's `sendKeys` calls `name`.
pub fn plan_usage(name: &str) -> Option<u32> {
    if let Some((_, usage)) = PLAN_KEYS.iter().find(|(n, _)| *n == name) {
        return Some(*usage);
    }
    match name.as_bytes() {
        [c @ b'a'..=b'z'] => Some(0x04 + u32::from(c - b'a')),
        [c @ b'1'..=b'9'] => Some(0x1e + u32::from(c - b'1')),
        [b'0'] => Some(0x27),
        _ => None,
    }
}

/// What a plan's `sendKeys` calls the key with HID usage `usage`; the inverse of [`plan_usage`].
pub fn plan_key(usage: u32) -> Option<String> {
    if let Some((n, _)) = PLAN_KEYS.iter().find(|(_, u)| *u == usage) {
        return Some((*n).to_owned());
    }
    let c = match usage {
        0x04..=0x1d => b'a' + (usage - 0x04) as u8,
        0x1e..=0x26 => b'1' + (usage - 0x1e) as u8,
        0x27 => b'0',
        _ => return None,
    };
    Some(char::from(c).to_string())
}

/// The modifier key named `name` (`CTRL`, `ALT`, `SHIFT`, `META`, `FN`, `SYM`: the left key of
/// each), or any keycode as [`keycode`] reads it (`CTRL_RIGHT`).
pub fn modifier(name: &str) -> Result<u16, String> {
    let upper = name.trim().to_ascii_uppercase();
    match MODIFIERS.iter().find(|(n, _)| *n == upper) {
        Some((_, code)) => Ok(*code),
        None => keycode(name),
    }
}

/// The keys one call presses, in order: `modifiers` then each `+`-joined part of `key` (the
/// parts before the last are modifiers too: `CTRL+SHIFT+Z`). Downs go in this order and ups in
/// reverse. A key named twice is pressed once.
pub fn combination(key: &str, modifiers: &[&str]) -> Result<Vec<u16>, String> {
    let parts: Vec<&str> = key.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("`{key}` has an empty key: join keys with `+`, as CTRL+C"));
    }
    let (last, before) = parts.split_last().ok_or("android_keycode is empty")?;
    let mut keys = Vec::new();
    for m in modifiers.iter().chain(before) {
        let code = modifier(m)?;
        if !keys.contains(&code) {
            keys.push(code);
        }
    }
    let code = keycode(last)?;
    if !keys.contains(&code) {
        keys.push(code);
    }
    if keys.len() > MAX_KEYS {
        return Err(format!("{} keys at once; at most {MAX_KEYS}", keys.len()));
    }
    Ok(keys)
}

/// The names of `keys` for a result: `KEYCODE_*`, or the number for one this table doesn't name.
pub fn names(keys: &[u16]) -> Vec<String> {
    keys.iter().map(|&k| name(k).unwrap_or_else(|| k.to_string())).collect()
}

/// How long the keys are held: `hold` when given; a long press's [`LONG_PRESS_HOLD`]; else
/// `None` (a tap: the path's own shortest press).
pub fn hold(long_press: bool, hold: Option<Duration>) -> Result<Option<Duration>, String> {
    match hold {
        Some(h) if h > MAX_HOLD => Err(format!("hold_ms {} is over {} s", h.as_millis(), MAX_HOLD.as_secs())),
        Some(h) => Ok(Some(h)),
        None => Ok(long_press.then_some(LONG_PRESS_HOLD)),
    }
}

/// The stock path's command: `input keyevent` for one key (`--longpress` for a long press with
/// no hold given, `--duration <ms>` with one), `input keycombination [-t <ms>]` for several.
pub fn stock_command(keys: &[u16], long_press: bool, hold_ms: Option<Duration>) -> String {
    let codes = keys.iter().map(u16::to_string).collect::<Vec<_>>().join(" ");
    match (keys.len(), hold_ms) {
        (1, Some(h)) => format!("input keyevent --duration {} {codes}", h.as_millis()),
        (1, None) if long_press => format!("input keyevent --longpress {codes}"),
        (1, None) => format!("input keyevent {codes}"),
        (_, Some(h)) => format!("input keycombination -t {} {codes}", h.as_millis()),
        (_, None) if long_press => format!("input keycombination -t {} {codes}", LONG_PRESS_HOLD.as_millis()),
        (_, None) => format!("input keycombination {codes}"),
    }
}

/// The Linux scan code emu's keyboard sends for Android keycode `code`: the first `qwerty2.kl`
/// line that maps to it. `None`: the keyboard has no such key.
pub fn scancode(code: u16) -> Option<u16> {
    let name = name(code)?;
    let bare = name.strip_prefix("KEYCODE_")?;
    QWERTY2_KL.iter().find(|(_, n)| *n == bare).map(|(scan, _)| *scan)
}

/// The Android keycode the guest's keyboard layout gives Linux scan code `scan`.
pub fn scancode_keycode(scan: u16) -> Option<u16> {
    QWERTY2_KL.iter().find(|(s, _)| *s == scan).and_then(|(_, n)| lookup(n))
}

/// `input keyevent` for single presses, one after the other.
pub fn keyevents_command(keys: &[u16]) -> String {
    format!("input keyevent {}", keys.iter().map(u16::to_string).collect::<Vec<_>>().join(" "))
}

/// Every key's scan code for the native path, or the first key the keyboard lacks.
pub fn scancodes(keys: &[u16]) -> Result<Vec<u16>, String> {
    keys.iter()
        .map(|&k| {
            scancode(k).ok_or_else(|| {
                let n = name(k).unwrap_or_else(|| k.to_string());
                format!("{n} has no key on emu's keyboard (qwerty2.kl maps no scan code to it)")
            })
        })
        .collect()
}

/// The console lines that press `scancodes` (downs in order) and those that release them (ups
/// in reverse), as `event send EV_KEY:<code>:<1|0>`.
pub fn console_presses(scancodes: &[u16]) -> (Vec<String>, Vec<String>) {
    let down = scancodes.iter().map(|c| format!("event send EV_KEY:{c}:1")).collect();
    let up = scancodes.iter().rev().map(|c| format!("event send EV_KEY:{c}:0")).collect();
    (down, up)
}

/// The HID keyboard usage (page 7) of an Android keycode, for the keys an iOS device's keyboard
/// has: letters, digits, punctuation, Enter, Escape, Tab, Space, Delete, the arrows, paging and F1-F12.
/// `None` for a key it has no usage for (HOME, POWER, VOLUME_UP: those are `button`s).
pub fn hid_usage(code: u16) -> Option<u32> {
    let code = u32::from(code);
    Some(match code {
        29..=54 => 0x04 + (code - 29),
        8..=16 => 0x1e + (code - 8),
        7 => 0x27,
        66 => 0x28,
        111 => 0x29,
        67 => 0x2a,
        61 => 0x2b,
        62 => 0x2c,
        69 => 0x2d,
        70 => 0x2e,
        71 => 0x2f,
        72 => 0x30,
        73 => 0x31,
        74 => 0x33,
        75 => 0x34,
        68 => 0x35,
        55 => 0x36,
        56 => 0x37,
        76 => 0x38,
        131..=142 => 0x3a + (code - 131),
        122 => 0x4a,
        92 => 0x4b,
        112 => 0x4c,
        123 => 0x4d,
        93 => 0x4e,
        22 => 0x4f,
        21 => 0x50,
        20 => 0x51,
        19 => 0x52,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_numbers_go_both_ways() {
        for (n, code) in [
            ("KEYCODE_HOME", 3),
            ("home", 3),
            ("3", 3),
            ("KEYCODE_0", 7),
            ("KEYCODE_1", 8),
            ("1", 1),
            ("KEYCODE_9", 16),
            ("A", 29),
            ("keycode_z", 54),
            ("F1", 131),
            ("F12", 142),
            ("NUMPAD_0", 144),
            ("BUTTON_16", 203),
            ("WAKEUP", 224),
            ("SEARCH", 84),
            ("APP_SWITCH", 187),
            ("MEDIA_PLAY_PAUSE", 85),
            ("BRIGHTNESS_UP", 221),
            ("CAMERA", 27),
            ("ASSIST", 219),
            ("VIDEO_APP_8", 296),
            ("DEMO_APP_4", 304),
            ("KEYCODE_11", 227),
            ("SCREENSHOT", 318),
        ] {
            assert_eq!(keycode(n), Ok(code), "{n}");
        }
        for code in 0..=LAST_NAMED {
            let n = name(code).unwrap_or_else(|| panic!("{code} has no name"));
            assert_eq!(keycode(&n), Ok(code), "{n} round trip");
        }
        assert_eq!(name(LAST_NAMED + 1), None);
        assert_eq!(keycode("400"), Ok(400), "a number past the table is sent as it is");
        assert!(keycode("F13").is_err() && keycode("NUMPAD_10").is_err() && keycode("FOO").is_err());
        assert!(keycode("KEYCODE_").expect_err("empty").contains("isn't an Android keycode"));
    }

    #[test]
    fn every_name_is_unique() {
        let (mut names, mut codes) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        for (n, c) in NAMED {
            assert!(names.insert(*n), "{n} twice");
            assert!(codes.insert(*c), "{c} twice");
            assert!(lookup(n) == Some(*c), "{n} is shadowed");
        }
    }

    #[test]
    fn combinations_put_modifiers_first_once() {
        assert_eq!(combination("CTRL+C", &[]), Ok(vec![113, 31]));
        assert_eq!(combination("meta + a", &[]), Ok(vec![117, 29]));
        assert_eq!(combination("KEYCODE_Z", &["ctrl", "shift"]), Ok(vec![113, 59, 54]));
        assert_eq!(combination("CTRL+V", &["CTRL"]), Ok(vec![113, 50]), "a modifier named twice is pressed once");
        assert_eq!(combination("ALT_RIGHT+TAB", &[]), Ok(vec![58, 61]), "any keycode may lead");
        assert_eq!(combination("26", &[]), Ok(vec![26]));
        assert!(combination("CTRL+", &[]).expect_err("empty").contains("empty key"));
        assert!(combination("HYPER+A", &[]).is_err());
        let many = ["A", "B", "C", "D", "E", "F", "G", "H"];
        assert!(combination("I", &many).expect_err("too many").contains("at most 8"));
    }

    #[test]
    fn the_stock_command_is_keyevent_or_keycombination() {
        assert_eq!(stock_command(&[224], false, None), "input keyevent 224");
        assert_eq!(stock_command(&[26], true, None), "input keyevent --longpress 26");
        assert_eq!(stock_command(&[26], true, Some(Duration::from_millis(1500))), "input keyevent --duration 1500 26");
        assert_eq!(stock_command(&[113, 31], false, None), "input keycombination 113 31");
        assert_eq!(stock_command(&[113, 31], true, None), "input keycombination -t 1000 113 31");
        assert_eq!(stock_command(&[113, 31], false, Some(Duration::from_millis(200))), "input keycombination -t 200 113 31");
    }

    #[test]
    fn hold_defaults_for_a_long_press_and_has_a_ceiling() {
        assert_eq!(hold(false, None), Ok(None));
        assert_eq!(hold(true, None), Ok(Some(LONG_PRESS_HOLD)));
        assert_eq!(hold(false, Some(Duration::from_millis(300))), Ok(Some(Duration::from_millis(300))));
        assert!(hold(true, Some(Duration::from_secs(61))).is_err());
    }

    #[test]
    fn scan_codes_follow_qwerty2_kl_and_reach_the_keyboard() {
        assert_eq!(scancode(4), Some(158), "BACK: the first line wins over ESC (1)");
        assert_eq!(scancode(3), Some(102));
        assert_eq!(scancode(113), Some(29));
        assert_eq!(scancode(31), Some(46), "C");
        assert_eq!(scancode(187), Some(580), "APP_SWITCH");
        assert_eq!(scancode(223), Some(142), "SLEEP");
        assert_eq!(scancode(68), Some(399), "GRAVE");
        for missing in [117, 224, 221, 92, 0] {
            assert_eq!(scancode(missing), None, "{missing} isn't on the keyboard");
        }
        for (scan, n) in QWERTY2_KL {
            assert!(crate::goldfish::keyboard_has(*scan), "{n}: the keyboard doesn't report {scan}, so the kernel would drop it");
            assert!(lookup(n).is_some(), "{n} isn't a keycode name");
        }
        let e = scancodes(&[117, 29]).expect_err("no meta");
        assert!(e.starts_with("KEYCODE_META_LEFT has no key"), "{e}");
        assert_eq!(scancodes(&[113, 31]), Ok(vec![29, 46]));
    }

    #[test]
    fn console_presses_release_in_reverse() {
        let (down, up) = console_presses(&[29, 46]);
        assert_eq!(down, ["event send EV_KEY:29:1", "event send EV_KEY:46:1"]);
        assert_eq!(up, ["event send EV_KEY:46:0", "event send EV_KEY:29:0"]);
    }

    #[test]
    fn android_keys_map_to_hid_usages() {
        let usage = |name: &str| hid_usage(keycode(name).expect(name));
        assert_eq!(usage("ENTER"), Some(0x28));
        assert_eq!(usage("KEYCODE_A"), Some(0x04));
        assert_eq!(usage("Z"), Some(0x1d));
        assert_eq!(usage("KEYCODE_1"), Some(0x1e));
        assert_eq!(usage("KEYCODE_0"), Some(0x27));
        assert_eq!(usage("ESCAPE"), Some(0x29));
        assert_eq!(usage("DEL"), Some(0x2a));
        assert_eq!(usage("F1"), Some(0x3a));
        assert_eq!(usage("F12"), Some(0x45));
        assert_eq!(usage("DPAD_UP"), Some(0x52));
        assert_eq!(usage("HOME"), None);
        assert_eq!(usage("VOLUME_UP"), None);
    }
}
