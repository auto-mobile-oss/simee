//! The app's SVG icons: 24-point stroke glyphs tinted with `currentColor`, and the Fluent set the
//! Windows look draws in their place.
//!
//! Callers name an icon once (`&icons::HOME`). [`install`] picks the set: with the Windows look on,
//! Rune's icon swap draws each name's entry in [`FLUENT`] instead, so no call site knows which set
//! it gets. The macOS look installs no swap and is the set below, unchanged.
//!
//! The Fluent set is a vendored subset of Microsoft's Fluent UI System Icons (MIT,
//! `assets/icons/fluent/LICENSE`): the 20-px Regular SVGs, each fill rewritten to `currentColor` so
//! `.color()` tints it. One table, [`FLUENT`], maps a simee icon to its Fluent name, so a reviewer
//! sees every mapping in one place; a test fails for an icon with no entry and for a file no entry
//! uses. Glyphs simee draws itself (the mark, device outlines, the cube) are not in the table and
//! draw as they are on every host.

use std::collections::HashMap;
use std::sync::OnceLock;

use rune::Icon;

macro_rules! icons {
    ($($name:ident = $id:literal, $body:literal;)*) => {
        $(pub static $name: Icon = Icon { name: concat!("simee-", $id), view: 24.0, body: $body };)*
        /// Every icon's id, for the test that each has a Fluent counterpart.
        #[cfg(test)]
        const IDS: &[&str] = &[$($id),*];
    };
}

/// The Fluent counterpart of each icon: simee's id, then the Fluent UI System Icons name of
/// `assets/icons/fluent/<name>.svg` (`ic_fluent_<name>_20_regular.svg` upstream; `_filled` names are the `_20_filled` files). Several icons may
/// share one file. Filled weights for toggled states are not vendored yet: the toggles that would
/// use them live in files other work is editing (docs/design/desktop-windows.md "Icons").
macro_rules! fluent {
    ($($id:literal => $file:literal;)*) => {
        static FLUENT: &[(&str, Icon)] = &[$((
            concat!("simee-", $id),
            Icon::svg(concat!("fluent-", $file), include_str!(concat!("../assets/icons/fluent/", $file, ".svg"))),
        ),)*];
        /// The files the table names, for the test that none in the folder is unused.
        #[cfg(test)]
        const FILES: &[&str] = &[$($file),*];
    };
}

fluent! {
    "home" => "home";
    "lock" => "lock_closed";
    "moon" => "weather_moon";
    "camera" => "camera";
    "power" => "power";
    "play" => "play";
    "pause" => "pause";
    "loop" => "arrow_repeat_all";
    "refresh" => "arrow_sync";
    "globe" => "globe";
    "folder" => "folder";
    "cpu" => "developer_board";
    "terminal" => "window_console";
    "trash" => "delete";
    "close" => "dismiss";
    "reveal" => "open";
    "copy" => "copy";
    "fingerprint" => "fingerprint";
    "face" => "scan_person";
    "bell" => "alert";
    "key" => "key";
    "alert" => "warning";
    "pin" => "location";
    "signal" => "cellular_data_3";
    "text-size" => "text_font_size";
    "minus" => "subtract";
    "plus" => "add";
    "contrast" => "circle_half_fill";
    "keyboard" => "keyboard";
    "layers" => "layer";
    "wifi-off" => "wifi_off";
    "gauge" => "gauge";
    "speaker-off" => "speaker_off";
    "record" => "record";
    "record-dot" => "circle_filled";
    "stop" => "stop_filled";
    "ring" => "target";
    "back" => "arrow_left";
    "recents" => "square";
    "rotate" => "arrow_rotate_clockwise";
    "fold-closed" => "phone";
    "fold-half" => "phone_tablet";
    "fold-open" => "tablet";
    "crown-up" => "arrow_circle_up";
    "crown-down" => "arrow_circle_down";
    "chevron-up" => "chevron_up";
    "chevron-down" => "chevron_down";
    "chevron-left" => "chevron_left";
    "chevron-right" => "chevron_right";
    "select" => "radio_button";
    "pen" => "edit";
    "island" => "phone";
    "face-on" => "phone";
    "flip" => "flip_horizontal";
    "car" => "vehicle_car";
    "link" => "link";
    "unlink" => "link_dismiss";
    "wrench" => "wrench";
    "preferences" => "text_bullet_list_square";
    "sliders" => "options";
    "database" => "database";
    "certificate" => "certificate";
    "memory" => "ram";
    "search" => "search";
    "star" => "star";
    "eye" => "eye";
    "eye-off" => "eye_off";
    "export" => "arrow_export";
    "sort" => "arrow_sort";
    "recordings" => "video_clip";
    "events" => "timeline";
    "sidebar-left" => "panel_left";
    "sidebar-right" => "panel_right";
    "split-right" => "split_horizontal";
    "split-down" => "split_vertical";
    "gear" => "settings";
    "tabs" => "tab_desktop";
}

/// The Fluent icon that draws in place of `icon`, or `None` for one simee draws itself.
fn fluent_for(icon: &Icon) -> Option<&'static Icon> {
    static BY_NAME: OnceLock<HashMap<&'static str, &'static Icon>> = OnceLock::new();
    BY_NAME.get_or_init(|| FLUENT.iter().map(|(name, fluent)| (*name, fluent)).collect()).get(icon.name).copied()
}

/// Draws the Fluent set where `windows` is true and the app's own set otherwise. Called once, with
/// the look the app starts in (`type_ramp::windows_look`).
pub fn install(windows: bool) {
    rune::text::set_icon_swap(windows.then_some(fluent_for as fn(&Icon) -> Option<&'static Icon>));
}

// Every body draws with stroke="currentColor" so `.color()` tints it.
icons! {
    HOME = "home", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 10.5 12 3l9 7.5"/><path d="M5 9.5V20h5v-6h4v6h5V9.5"/></g>"#;
    LOCK = "lock", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/></g>"#;
    MOON = "moon", r#"<path d="M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>"#;
    CAMERA = "camera", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="M4 8h3l2-3h6l2 3h3a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1Z"/><circle cx="12" cy="13.5" r="3.5"/></g>"#;
    POWER = "power", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M12 3v9"/><path d="M6.3 6.8a8 8 0 1 0 11.4 0"/></g>"#;
    PLAY = "play", r#"<path d="M7 4.5v15l12.5-7.5L7 4.5Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>"#;
    PAUSE = "pause", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><rect x="6.5" y="5" width="3.5" height="14" rx="1"/><rect x="14" y="5" width="3.5" height="14" rx="1"/></g>"#;
    LOOP = "loop", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 11V9.5A3.5 3.5 0 0 1 7.5 6H19"/><path d="m16 3 3 3-3 3"/><path d="M20 13v1.5a3.5 3.5 0 0 1-3.5 3.5H5"/><path d="m8 21-3-3 3-3"/></g>"#;
    REFRESH = "refresh", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20 11a8 8 0 0 0-14.6-4.5L3 9"/><path d="M3 4v5h5"/><path d="M4 13a8 8 0 0 0 14.6 4.5L21 15"/><path d="M21 20v-5h-5"/></g>"#;
    GLOBE = "globe", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3Z"/></g>"#;
    FOLDER = "folder", r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>"#;
    CPU = "cpu", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="6" y="6" width="12" height="12" rx="2"/><rect x="9.5" y="9.5" width="5" height="5" rx="0.5"/><path d="M9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3"/></g>"#;
    TERMINAL = "terminal", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M12.5 15H17"/></g>"#;
    TRASH = "trash", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6"/></g>"#;
    CLOSE = "close", r#"<path d="M6 6l12 12M18 6 6 18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>"#;
    REVEAL = "reveal", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 4h6v6M20 4l-9 9"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/></g>"#;
    COPY = "copy", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a2 2 0 0 1 2-2h8"/></g>"#;
    FINGERPRINT = "fingerprint", r#"<g fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><path d="M6.5 6.5a7.5 7.5 0 0 1 12.5 5.5v1.5"/><path d="M4.5 11a7.5 7.5 0 0 1 1-3.5M4.5 15v-2"/><path d="M8 19.5c.8-2 1-4 1-6.5a3 3 0 0 1 6 0c0 2.8-.3 5.3-1.2 7.5"/><path d="M12 13c0 3-.5 5.5-1.7 7.5M18.5 17.5c-.2 1-.5 2-.9 3"/></g>"#;
    FACE = "face", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 8V5a1 1 0 0 1 1-1h3M16 4h3a1 1 0 0 1 1 1v3M20 16v3a1 1 0 0 1-1 1h-3M8 20H5a1 1 0 0 1-1-1v-3"/><path d="M9 9.5v1M15 9.5v1M12 9.5V13h-1M9.5 16a4 4 0 0 0 5 0"/></g>"#;
    BELL = "bell", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15L6 16Z"/><path d="M10 20.5a2 2 0 0 0 4 0"/></g>"#;
    KEY = "key", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="15" r="4"/><path d="M11 12 20 3M16.5 6.5 19 9M14 9l2 2"/></g>"#;
    ALERT = "alert", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3.5 2.5 20h19L12 3.5Z"/><path d="M12 10v4.5M12 17.5v.01"/></g>"#;
    PIN = "pin", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="M12 21s-6.5-6-6.5-11a6.5 6.5 0 0 1 13 0c0 5-6.5 11-6.5 11Z"/><circle cx="12" cy="10" r="2.3"/></g>"#;
    SIGNAL = "signal", r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 19v-3M10 19v-6M15 19V9M20 19V5"/></g>"#;
    TEXT_SIZE = "text-size", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 19 8 6l5 13M4.8 14.5h6.4M15 19l3-7.5 3 7.5M16 16.5h4"/></g>"#;
    MINUS = "minus", r#"<path d="M5 12h14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>"#;
    TABS = "tabs", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9h18v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V9Z"/><path d="M3 9V5a1 1 0 0 1 1-1h5l1.5 5M10.5 4h5l1.5 5"/></g>"#;
    PLUS = "plus", r#"<path d="M12 5v14M5 12h14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>"#;
    CONTRAST = "contrast", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="9"/><path d="M12 3a9 9 0 0 1 0 18Z" fill="currentColor"/></g>"#;
    KEYBOARD = "keyboard", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="2.5" y="6" width="19" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M6 14h.01M18 14h.01M9 14h6"/></g>"#;
    FACE_ON = "face-on", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8V4h4M17 4h4v4M21 16v4h-4M7 20H3v-4"/><rect x="8.5" y="6.5" width="7" height="11" rx="1.5"/></g>"#;
    FLIP = "flip", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="8.5" y="4" width="7" height="16" rx="1.5"/><path d="M5 9a8 4 0 0 0 0 6M3.5 13.5 5 15l1.5-1.5M19 15a8 4 0 0 0 0-6M20.5 10.5 19 9l-1.5 1.5"/></g>"#;
    LAYERS = "layers", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="m12 3 9 5-9 5-9-5 9-5Z"/><path d="m3 12 9 5 9-5M3 16l9 5 9-5"/></g>"#;
    WIFI_OFF = "wifi-off", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M3 3l18 18"/><path d="M8.5 16.5a5 5 0 0 1 7 0M5 12.5a10 10 0 0 1 5-2.6M14.3 10a10 10 0 0 1 4.7 2.5M2 8.8a15 15 0 0 1 4.2-2.6M10.5 5.1A15 15 0 0 1 22 8.8"/><path d="M12 20h.01"/></g>"#;
    GAUGE = "gauge", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4.5 18a9 9 0 1 1 15 0"/><path d="m12 13 4-5"/><circle cx="12" cy="13" r="1.2" fill="currentColor"/></g>"#;
    SPEAKER_OFF = "speaker-off", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/><path d="m16 9.5 5 5M21 9.5l-5 5"/></g>"#;
    RECORD = "record", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="8.5"/><circle cx="12" cy="12" r="3.5" fill="currentColor"/></g>"#;
    // The record button (#1053): a filled dot, a stop square, and the ring's looping arrow.
    RECORD_DOT = "record-dot", r#"<circle cx="12" cy="12" r="6.5" fill="currentColor"/>"#;
    STOP = "stop", r#"<rect x="6.5" y="6.5" width="11" height="11" rx="2" fill="currentColor"/>"#;
    RING = "ring", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.5" stroke-dasharray="3 2.2"/><circle cx="12" cy="12" r="3" fill="currentColor"/></g>"#;
    BACK = "back", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5"/><path d="m11 6-6 6 6 6"/></g>"#;
    RECENTS = "recents", r#"<rect x="5" y="5" width="14" height="14" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.8"/>"#;
    ROTATE = "rotate", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20 12a8 8 0 1 1-2.3-5.7L20 8.5"/><path d="M20 3.5v5h-5"/></g>"#;
    FOLD_CLOSED = "fold-closed", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><rect x="7" y="3" width="10" height="18" rx="2"/><path d="M10 3v18"/></g>"#;
    FOLD_HALF = "fold-half", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 19h9l9-9"/><path d="M12 19V5a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v14"/></g>"#;
    FOLD_OPEN = "fold-open", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M12 4v16" stroke-dasharray="2 2"/></g>"#;
    CROWN_UP = "crown-up", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 14a6 6 0 0 1 12 0"/><path d="m15 6 3 2-3 2"/><path d="M12 14v6"/></g>"#;
    CROWN_DOWN = "crown-down", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 10a6 6 0 0 0 12 0"/><path d="m15 18 3-2-3-2"/><path d="M12 10V4"/></g>"#;
    CHEVRON_UP = "chevron-up", r#"<path d="m6 15 6-6 6 6" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#;
    CHEVRON_DOWN = "chevron-down", r#"<path d="m6 9 6 6 6-6" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#;
    CHEVRON_LEFT = "chevron-left", r#"<path d="m15 6-6 6 6 6" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#;
    CHEVRON_RIGHT = "chevron-right", r#"<path d="m9 6 6 6-6 6" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#;
    SELECT = "select", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="8.5"/><circle cx="12" cy="12" r="3" fill="currentColor"/></g>"#;
    PEN = "pen", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M15.5 4.5 19.5 8.5 8.5 19.5H4.5v-4L15.5 4.5Z"/><path d="m13 7 4 4"/></g>"#;
    ISLAND = "island", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><rect x="6" y="2.5" width="12" height="19" rx="3"/><rect x="9.5" y="4.8" width="5" height="1.8" rx="0.9" fill="currentColor"/></g>"#;
    LINK = "link", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/></g>"#;
    UNLINK = "unlink", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M15.5 13.5l3.2-3.2a4 4 0 0 0-5.7-5.7l-1.5 1.5"/><path d="M8.5 10.5l-3.2 3.2a4 4 0 0 0 5.7 5.7l1.5-1.5"/><path d="M4 4l16 16"/></g>"#;
    CAR = "car", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M5 11 7 6h10l2 5"/><rect x="3" y="11" width="18" height="6" rx="1.5"/><path d="M6 17v2M18 17v2"/><circle cx="7.5" cy="14" r="0.8" fill="currentColor"/><circle cx="16.5" cy="14" r="0.8" fill="currentColor"/></g>"#;
    // The sidebar's panes (#662): Tools, Preferences, Database, Certificates and Memory.
    WRENCH = "wrench", r#"<path d="M14.7 6.3a4 4 0 0 0 5 5L12 19a2.1 2.1 0 0 1-3-3l7.7-7.7a4 4 0 0 1-2-2Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>"#;
    PREFERENCES = "preferences", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="3.5" width="16" height="17" rx="2.5"/><path d="M8 8.5h8M8 12h8M8 15.5h5"/></g>"#;
    SLIDERS = "sliders", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/></g>"#;
    DATABASE = "database", r#"<g fill="none" stroke="currentColor" stroke-width="1.8"><ellipse cx="12" cy="6" rx="7" ry="3"/><path d="M5 6v12c0 1.7 3.1 3 7 3s7-1.3 7-3V6M5 12c0 1.7 3.1 3 7 3s7-1.3 7-3"/></g>"#;
    CERTIFICATE = "certificate", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 5 6v5c0 4.5 3 8.2 7 10 4-1.8 7-5.5 7-10V6l-7-3Z"/><path d="m9 12 2 2 4-4"/></g>"#;
    MEMORY = "memory", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="3" y="7" width="18" height="10" rx="1.5"/><path d="M7 10v4M11 10v4M15 10v4M6 17v3M10 17v3M14 17v3M18 17v3"/></g>"#;
    // The Tools pane (#279): the palette's search, pins, Customize, and show or hide.
    SEARCH = "search", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="11" cy="11" r="6.5"/><path d="m16 16 4.5 4.5"/></g>"#;
    STAR = "star", r#"<path d="M12 3.5l2.6 5.4 5.9.8-4.3 4.1 1 5.9L12 17l-5.2 2.7 1-5.9L3.5 9.7l5.9-.8L12 3.5Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>"#;
    EYE = "eye", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12Z"/><circle cx="12" cy="12" r="3"/></g>"#;
    EYE_OFF = "eye-off", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12Z"/><circle cx="12" cy="12" r="3"/><path d="M4 4l16 16"/></g>"#;
    // macOS's square.and.arrow.up: a tray with an arrow leaving it (the Network pane's HAR export, #710).
    EXPORT = "export", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12"/><path d="m7.5 7.5 4.5-4.5 4.5 4.5"/><path d="M8 11H6a1 1 0 0 0-1 1v8a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-8a1 1 0 0 0-1-1h-2"/></g>"#;
    // The device list's sort control (#277, #701).
    SORT = "sort", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M4 12h11M4 17h6"/></g>"#;
    // The Recordings pane (#1065): a screen with the record dot.
    RECORDINGS = "recordings", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="3"/><circle cx="12" cy="12" r="3"/></g>"#;
    // The Events pane (#1056): a time line with events on it.
    EVENTS = "events", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 4v16"/><circle cx="6" cy="7" r="1.5"/><circle cx="6" cy="17" r="1.5"/><path d="M10 7h10M10 12h7M10 17h10"/></g>"#;
    // macOS's sidebar.left and sidebar.right: a window with its leading or trailing column.
    SIDEBAR_LEFT = "sidebar-left", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M9.5 4.5v15M5.5 8.5h1.5M5.5 11h1.5"/></g>"#;
    SIDEBAR_RIGHT = "sidebar-right", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M14.5 4.5v15M17 8.5h1.5M17 11h1.5"/></g>"#;
    // The stage's split controls (#1457): a pane halved side by side, or one above the other.
    SPLIT_RIGHT = "split-right", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M12 4.5v15"/></g>"#;
    SPLIT_DOWN = "split-down", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M3 12h18"/></g>"#;
    GEAR = "gear", r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M12 2.5v2.6M12 18.9v2.6M2.5 12h2.6M18.9 12h2.6M5.3 5.3l1.8 1.8M16.9 16.9l1.8 1.8M5.3 18.7l1.8-1.8M16.9 7.1l1.8-1.8"/><circle cx="12" cy="12" r="6.3"/></g>"#;
}

/// Every icon, for tests that check each one renders.
#[cfg(test)]
pub static ALL: &[&Icon] = &[
    &HOME,
    &LOCK,
    &MOON,
    &CAMERA,
    &POWER,
    &PLAY,
    &PAUSE,
    &LOOP,
    &REFRESH,
    &GLOBE,
    &FOLDER,
    &CPU,
    &TERMINAL,
    &TRASH,
    &CLOSE,
    &REVEAL,
    &COPY,
    &FINGERPRINT,
    &FACE,
    &BELL,
    &KEY,
    &ALERT,
    &PIN,
    &SIGNAL,
    &TEXT_SIZE,
    &MINUS,
    &PLUS,
    &CONTRAST,
    &KEYBOARD,
    &LAYERS,
    &FACE_ON,
    &FLIP,
    &ISLAND,
    &RECORD_DOT,
    &STOP,
    &RING,
    &BACK,
    &RECENTS,
    &ROTATE,
    &FOLD_CLOSED,
    &FOLD_HALF,
    &FOLD_OPEN,
    &CROWN_UP,
    &CROWN_DOWN,
    &CHEVRON_UP,
    &CHEVRON_DOWN,
    &CHEVRON_LEFT,
    &CHEVRON_RIGHT,
    &SELECT,
    &PEN,
    &CAR,
    &LINK,
    &UNLINK,
    &WRENCH,
    &SLIDERS,
    &PREFERENCES,
    &DATABASE,
    &CERTIFICATE,
    &MEMORY,
    &SIDEBAR_LEFT,
    &SIDEBAR_RIGHT,
    &SEARCH,
    &STAR,
    &EYE,
    &EYE_OFF,
    &EXPORT,
    &SORT,
    &SPLIT_RIGHT,
    &SPLIT_DOWN,
    &RECORDINGS,
    &EVENTS,
    &GEAR,
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_icon_has_a_fluent_counterpart() {
        let have: BTreeSet<String> = FLUENT.iter().map(|(name, _)| (*name).to_owned()).collect();
        let missing: Vec<&str> = IDS.iter().copied().filter(|id| !have.contains(&format!("simee-{id}"))).collect();
        assert!(missing.is_empty(), "icons with no Fluent entry in the `fluent!` table: {missing:?}");
        let known: BTreeSet<String> = IDS.iter().map(|id| format!("simee-{id}")).collect();
        let stray: Vec<&String> = have.difference(&known).collect();
        assert!(stray.is_empty(), "`fluent!` entries for icons that don't exist: {stray:?}");
    }

    #[test]
    fn the_swap_draws_each_listed_icon_as_its_fluent_entry() {
        for icon in ALL {
            let fluent = fluent_for(icon).unwrap_or_else(|| panic!("{} has no Fluent entry", icon.name));
            assert!(fluent.name.starts_with("fluent-"), "{}", fluent.name);
        }
        assert_eq!(fluent_for(&HOME).unwrap().name, "fluent-home");
    }

    #[test]
    fn simee_drawn_glyphs_are_left_alone() {
        let own = Icon { name: "simee-the-mark", view: 24.0, body: "" };
        assert!(fluent_for(&own).is_none());
    }

    #[test]
    fn the_vendored_svgs_are_square_tintable_and_all_used() {
        for (_, icon) in FLUENT {
            assert_eq!(icon.view_box(), Some([0.0, 0.0, 20.0, 20.0]), "{}", icon.name);
            assert!(icon.body.contains("currentColor"), "{} draws in a fixed color", icon.name);
            assert!(!icon.body.contains("fill=\"#"), "{} has a literal fill", icon.name);
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons/fluent");
        let mut unused = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "svg") {
                let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
                if !FILES.contains(&stem.as_str()) {
                    unused.push(stem);
                }
            }
        }
        assert!(unused.is_empty(), "SVGs in assets/icons/fluent that no `fluent!` entry names: {unused:?}");
    }

    /// The macOS set draws by its own names; the swap is the only difference between looks.
    #[test]
    fn the_apps_own_icons_are_unchanged_without_the_swap() {
        assert_eq!(HOME.name, "simee-home");
        assert_eq!(HOME.view, 24.0);
    }
}
