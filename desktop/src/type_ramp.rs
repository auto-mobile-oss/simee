//! The Windows look's type: Segoe UI Variable, Cascadia Mono, and the Fluent ramp
//! (docs/design/desktop-windows.md "Type").
//!
//! - **Families:** [`apply`] sets the app's sans and mono slots. On Windows the sans slot is
//!   `Segoe UI Variable, Segoe UI` (Segoe UI on Windows 10) and the mono slot is Rune's system
//!   mono, Cascadia Mono then Consolas. No Segoe font is bundled: Microsoft doesn't license them for
//!   redistribution.
//! - **Scenes:** a test or `tooling` build registers Selawik (SIL OFL 1.1, bundled in
//!   `assets/fonts/selawik/` with its license) as the sans slot under the Windows look, so scene
//!   text has Segoe UI's widths on every host.
//! - **Takes (#3006):** a take is a headless `--scene-script` run ([`is_take`], read from the
//!   process args, so a `--scene-script` capture to frames, a PNG or a video all count). A take
//!   pins sans to Selawik and mono to Cascadia Mono (SIL OFL 1.1, `assets/fonts/cascadia-mono/`
//!   with its license), whatever the look and whatever the host, so a reel's text is the same
//!   bytes everywhere. Both fonts are in every build, since a shipped binary can record a take;
//!   the normal window never registers them outside the Windows look in a test or `tooling` build.
//! - **Ramp:** the Fluent size for each of `rune::tok::type_`'s roles, as functions with the same
//!   names, so a call site moves from `type_::LABEL` to `type_ramp::label()` and nothing else. The
//!   Settings window has moved; the rest of the desktop still reads `type_` and moves file by file
//!   (`SECTION`, with Subtitle 20 and Title 28 for dialogs, join when a caller does). Which look is
//!   on is [`windows_look`] until the host look (#2019) replaces it.

use std::sync::OnceLock;

use rune::AppSpec;
use rune::tok::{Family, TextStyle, type_};

use crate::icons;

/// Which look the app starts in: `SIMEE_LOOK=windows` or `macos` says so, and the host decides
/// otherwise. Read once, at `apply`, since every text element asks each frame. A stand-in for `HostLook` (#2019), which owns the choice once it lands.
pub fn windows_look() -> bool {
    static LOOK: OnceLock<bool> = OnceLock::new();
    *LOOK.get_or_init(|| look_named(std::env::var("SIMEE_LOOK").ok().as_deref()))
}

fn look_named(name: Option<&str>) -> bool {
    match name.map(str::trim) {
        Some(n) if n.eq_ignore_ascii_case("windows") => true,
        Some(n) if n.eq_ignore_ascii_case("macos") => false,
        _ => cfg!(windows),
    }
}

/// Selawik's Regular and Semibold, the scene stand-in for Segoe UI.
static SELAWIK_REGULAR: &[u8] = include_bytes!("../assets/fonts/selawik/selawk.ttf");
/// Selawik Semibold.
static SELAWIK_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/selawik/selawksb.ttf");
#[cfg(any(test, feature = "tooling"))]
static SELAWIK: &[&[u8]] = &[SELAWIK_REGULAR, SELAWIK_SEMIBOLD];

/// Cascadia Mono Regular, the take's mono slot.
static CASCADIA_MONO: &[u8] = include_bytes!("../assets/fonts/cascadia-mono/CascadiaMono-Regular.ttf");

/// What the sans slot is named under the Windows look on a real Windows machine.
const SEGOE: &str = "Segoe UI Variable, Segoe UI";

/// Rune's default mono slot: the system mono (`Family::SystemMono`'s families).
const SYSTEM_MONO: &str = "ui-monospace";

/// The fonts and families the Windows look draws with: (font files to register, sans, mono).
fn windows_fonts() -> (&'static [&'static [u8]], &'static str, &'static str) {
    #[cfg(any(test, feature = "tooling"))]
    return (SELAWIK, "Selawik", SYSTEM_MONO);
    #[cfg(not(any(test, feature = "tooling")))]
    (&[], SEGOE, SYSTEM_MONO)
}

/// Selawik and Cascadia Mono's files, and the families they name: what a take draws with.
const TAKE_FONTS: [&[u8]; 3] = [SELAWIK_REGULAR, SELAWIK_SEMIBOLD, CASCADIA_MONO];

/// The fonts and families a take draws with, whatever the look.
fn take_fonts() -> (&'static [&'static [u8]], &'static str, &'static str) {
    (&TAKE_FONTS, "Selawik", "Cascadia Mono")
}

/// Whether `argv` (the process's args after the program name) is a take: a headless
/// `--scene-script` run (`--scene-script FILE` or `--scene-script=FILE`).
pub fn take_in(argv: &[String]) -> bool {
    argv.iter().any(|a| a == crate::scene::script::FLAG || a.strip_prefix(crate::scene::script::FLAG).is_some_and(|r| r.starts_with('=')))
}

/// Whether this process is a take.
pub fn is_take() -> bool {
    static TAKE: OnceLock<bool> = OnceLock::new();
    *TAKE.get_or_init(|| take_in(&std::env::args().skip(1).collect::<Vec<_>>()))
}

/// The fonts `look` and `take` give the app: none for the macOS look outside a take.
fn fonts_for(windows: bool, take: bool) -> Option<(&'static [&'static [u8]], &'static str, &'static str)> {
    if take {
        Some(take_fonts())
    } else if windows {
        Some(windows_fonts())
    } else {
        None
    }
}

/// Gives `spec` the fonts of the look the app starts in (a take's, whatever the look) and installs
/// that look's icons. The macOS look outside a take changes nothing.
pub fn apply<S: 'static>(spec: &mut AppSpec<S>) {
    let windows = windows_look();
    icons::install(windows);
    if let Some((fonts, sans, mono)) = fonts_for(windows, is_take()) {
        spec.fonts = fonts;
        spec.families = (sans, mono);
    }
}

/// A Fluent ramp style: size, weight and the line height Fluent sets (Rune's default is 1.25 times
/// the size, which is shorter than Fluent's at 14).
const fn fluent(size: f32, weight: f32, line: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(line)
}

/// Body, 14 / 400, line 20: list rows, fields, pane text. (macOS `BODY`.)
pub const BODY: TextStyle = fluent(14.0, 400.0, 20.0);
/// Caption, 12 / 400, line 16: toolbar labels, hints, badges. Fluent has no 500, so it is 400.
pub const LABEL: TextStyle = fluent(12.0, 400.0, 16.0);
/// Body Strong, 14 / 600, line 20: pane titles.
pub const TITLE: TextStyle = fluent(14.0, 600.0, 20.0);
/// Cascadia Mono 12 / 400, line 16: mono labels.
pub const MONO_CAPTION: TextStyle = fluent(12.0, 400.0, 16.0).family(Family::SystemMono);

/// `BODY` for the look that is on.
pub fn body() -> TextStyle {
    pick(BODY, type_::BODY)
}
/// `LABEL` for the look that is on.
pub fn label() -> TextStyle {
    pick(LABEL, type_::LABEL)
}
/// `TITLE` for the look that is on.
pub fn title() -> TextStyle {
    pick(TITLE, type_::TITLE)
}
/// `MONO_CAPTION` for the look that is on.
pub fn mono_caption() -> TextStyle {
    pick(MONO_CAPTION, type_::MONO_CAPTION)
}

fn pick(windows: TextStyle, own: TextStyle) -> TextStyle {
    if windows_look() { windows } else { own }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_is_named_by_the_environment_and_the_host_otherwise() {
        assert!(look_named(Some("windows")));
        assert!(look_named(Some(" Windows ")));
        assert!(!look_named(Some("macos")));
        assert_eq!(look_named(None), cfg!(windows));
        assert_eq!(look_named(Some("")), cfg!(windows));
    }

    #[test]
    fn the_ramp_is_fluents() {
        let rows = [(BODY, 14.0, 400.0, 20.0), (LABEL, 12.0, 400.0, 16.0), (TITLE, 14.0, 600.0, 20.0), (MONO_CAPTION, 12.0, 400.0, 16.0)];
        for (style, size, weight, line) in rows {
            assert_eq!((style.size, style.weight, style.line_px()), (size, weight, line));
        }
        assert_eq!(MONO_CAPTION.family, Family::SystemMono);
        assert_eq!(BODY.family, Family::Sans);
    }

    #[test]
    fn no_fluent_role_is_medium_weight() {
        for style in [BODY, LABEL, TITLE, MONO_CAPTION] {
            assert!(style.weight == 400.0 || style.weight == 600.0);
        }
    }

    #[test]
    fn scenes_register_selawik_as_the_sans_slot() {
        let (fonts, sans, mono) = windows_fonts();
        assert_eq!(fonts.len(), 2);
        assert!(fonts.iter().all(|f| f.len() > 10_000 && f[..4] == [0, 1, 0, 0]), "not TrueType");
        assert_eq!((sans, mono), ("Selawik", "ui-monospace"));
        assert!(SEGOE.starts_with("Segoe UI Variable"));
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_scene_script_run_is_a_take() {
        assert!(take_in(&argv(&["--scene", "demo", "--scene-script", "t.json", "--video", "o.mp4"])));
        assert!(take_in(&argv(&["--scene-script=t.json", "--snap", "o.png"])));
        assert!(!take_in(&argv(&["--scene", "demo", "--snap", "o.png"])));
        assert!(!take_in(&argv(&["--scene-scripts"])));
        assert!(!take_in(&[]));
    }

    #[test]
    fn a_take_names_selawik_and_cascadia_mono_under_both_looks() {
        for windows in [true, false] {
            let (fonts, sans, mono) = fonts_for(windows, true).expect("a take always has fonts");
            assert_eq!((sans, mono), ("Selawik", "Cascadia Mono"), "windows look: {windows}");
            assert_eq!(fonts.len(), 3);
            assert!(fonts.iter().all(|f| f.len() > 10_000 && f[..4] == [0, 1, 0, 0]), "not TrueType");
        }
    }

    #[test]
    fn the_window_outside_a_take_is_unchanged() {
        assert!(fonts_for(false, false).is_none());
        let (_, sans, mono) = fonts_for(true, false).expect("windows look");
        assert_eq!((sans, mono), ("Selawik", "ui-monospace"));
    }

    #[test]
    fn the_macos_look_keeps_the_stock_sizes() {
        assert_eq!(type_::BODY.size, 13.0);
        assert_eq!(type_::LABEL.weight, 500.0);
    }
}
