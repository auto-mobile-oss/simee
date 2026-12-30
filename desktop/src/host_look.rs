//! What the host's own look gives the window (#2019, `docs/design/desktop-windows.md` "Backdrop
//! and color"): the macOS theme as it always was, and on Windows 11 Fluent's neutrals over Mica,
//! the accent, the system's light or dark, and the contrast themes' system colors.
//!
//! - [`Look`] is which host's look is drawn: the host's own, or Windows' by `SIMEE_LOOK=windows`
//!   (so scenes on any host render it) or a scene's choice (`Main::look`).
//! - [`HostLook`] is one frame's facts (look, dark, contrast theme, whether Mica shows) and what
//!   follows from them: [`HostLook::theme`], [`HostLook::accent`], the layer fills.
//! - [`begin_frame`] makes the view's facts ambient for the frame, so a button deep in the tree
//!   reads [`accent`] without a parameter; [`configure`] asks Rune for Mica.
//!
//! Mica needs a transparent window on Rune's DX12 DirectComposition swap chain; anywhere else
//! Rune keeps no backdrop, `Cx::window_backdrop()` says so, and the solid base color is drawn.

use std::cell::Cell;

use rune::tok::{self, Theme};
use rune::{Color, Cx, SystemAccent, SystemContrast};

use crate::State;

/// This build runs on Windows and draws its look by default. Unit tests keep the macOS look on
/// every host, so their color assertions mean one thing; a test asks for Windows' with [`Look::Windows`].
const HOST_IS_WINDOWS: bool = cfg!(windows) && !cfg!(test);

/// Which host's look the window draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// This build's host (macOS, or Windows on Windows).
    #[default]
    Host,
    /// The Windows 11 look, on any host.
    Windows,
}

impl Look {
    /// `SIMEE_LOOK`'s value: `windows` (any case) chooses the Windows look; anything else, the host's.
    pub fn parse(value: Option<&str>) -> Look {
        match value {
            Some(v) if v.trim().eq_ignore_ascii_case("windows") => Look::Windows,
            _ => Look::Host,
        }
    }

    /// `SIMEE_LOOK` as this process started with it.
    pub fn from_env() -> Look {
        static ENV: std::sync::OnceLock<Look> = std::sync::OnceLock::new();
        *ENV.get_or_init(|| Look::parse(std::env::var("SIMEE_LOOK").ok().as_deref()))
    }

    /// Whether this is the Windows look.
    pub fn is_windows(self) -> bool {
        self == Look::Windows || HOST_IS_WINDOWS
    }
}

/// Windows 11's default accent, `#0078D4`, as WinUI's `AccentFillColorDefault` maps it
/// (`SystemAccentColorDark1` on light, `SystemAccentColorLight2` on dark): the Windows look's
/// accent where Rune has no Windows accent to report, which is headless runs, the Windows look
/// emulated on another host, and a Windows without `UISettings`. On Windows Rune reads the
/// user's accent with the same mapping and follows changes live (anomalyco/rune#3875, #2005).
const ACCENT_LIGHT: &str = "#005FB8";
const ACCENT_DARK: &str = "#60CDFF";

/// One role of the Windows neutrals: its value in light and in dark (sRGB with alpha).
pub struct Pair(&'static str, &'static str);

impl Pair {
    pub fn get(&self, dark: bool) -> Color {
        let hex = if dark { self.1 } else { self.0 };
        rune::color::hex(hex).unwrap_or(Color::TRANSPARENT)
    }
}

/// The WinUI theme resources `docs/design/desktop-windows.md` records, by role: the whole table,
/// including the rows no surface draws yet.
#[allow(dead_code)]
pub mod neutrals {
    use super::Pair;

    /// `SolidBackgroundFillColorBase`, and Mica's fallback.
    pub const BASE: Pair = Pair("#F3F3F3", "#202020");
    /// `LayerFillColorDefault`: the stage's and inspector's content layer.
    pub const LAYER: Pair = Pair("#FFFFFF80", "#3A3A3A4C");
    /// `CardBackgroundFillColorDefault`.
    pub const CARD: Pair = Pair("#FFFFFFB3", "#FFFFFF0D");
    /// `ControlFillColorDefault`.
    pub const CONTROL: Pair = Pair("#FFFFFFB3", "#FFFFFF0F");
    /// `SubtleFillColorSecondary`.
    pub const HOVER: Pair = Pair("#00000009", "#FFFFFF0F");
    /// `SubtleFillColorTertiary`.
    pub const PRESS: Pair = Pair("#00000006", "#FFFFFF0A");
    /// `ControlStrokeColorDefault` and `DividerStrokeColorDefault`.
    pub const STROKE: Pair = Pair("#0000000F", "#FFFFFF12");
    /// `TextFillColorPrimary`.
    pub const TEXT: Pair = Pair("#000000E4", "#FFFFFF");
    /// `TextFillColorSecondary`.
    pub const TEXT_SECONDARY: Pair = Pair("#0000009E", "#FFFFFFC5");
    /// `TextFillColorTertiary`.
    pub const TEXT_TERTIARY: Pair = Pair("#00000072", "#FFFFFF87");
    /// `TextFillColorDisabled`.
    pub const TEXT_DISABLED: Pair = Pair("#0000005C", "#FFFFFF5D");
    /// `SmokeFillColorDefault`.
    pub const SMOKE: Pair = Pair("#0000004D", "#0000004D");
    /// `TextOnAccentFillColorPrimary`.
    pub const TEXT_ON_ACCENT: Pair = Pair("#FFFFFF", "#000000");
    /// A flyout's and menu's opaque surface (`SolidBackgroundFillColorQuarternary`'s neighbor):
    /// translucent card fills would show the content through a menu.
    pub const FLYOUT: Pair = Pair("#FCFCFC", "#2C2C2C");
}

/// One frame's host facts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostLook {
    pub look: Look,
    pub dark: bool,
    /// The system's contrast theme, when one is on: no backdrop, the system's colors only.
    pub contrast: Option<SystemContrast>,
    /// Mica is on the window and drawn: the window's, the panes' and the title band's fills are
    /// transparent over it.
    pub mica: bool,
    /// Rune's accent (`Cx::accent`) when it is the user's own, `None` while it is Rune's fallback,
    /// macOS's blue (#2005).
    pub system_accent: Option<Color>,
}

/// What the system says, as a window's `Cx` has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sys {
    pub dark: bool,
    pub contrast: Option<SystemContrast>,
    pub reduced_transparency: bool,
    /// Rune applied the window's backdrop.
    pub backdrop: bool,
    pub accent: Color,
}

impl Sys {
    pub fn read<S>(cx: &Cx<S>) -> Sys {
        Sys {
            dark: cx.system_dark(),
            contrast: cx.system_contrast(),
            reduced_transparency: cx.system_reduced_transparency(),
            backdrop: cx.window_backdrop().is_active(),
            accent: cx.accent(),
        }
    }
}

/// The look a window draws: a scene's choice, else `SIMEE_LOOK`'s, else the host's.
pub fn look_of(s: &State) -> Look {
    match s.settings_ui.look {
        Look::Host => Look::from_env(),
        chosen => chosen,
    }
}

impl HostLook {
    /// The main window's facts for this frame.
    pub fn of(s: &State, cx: &Cx<State>) -> HostLook {
        HostLook::resolve(look_of(s), s.dark, s.settings_ui.contrast, Sys::read(cx))
    }

    /// The facts from the look, the app's own scheme (`app_dark`), a contrast theme a scene
    /// forces, and the system's.
    pub fn resolve(look: Look, app_dark: bool, forced_contrast: Option<SystemContrast>, sys: Sys) -> HostLook {
        let windows = look.is_windows();
        // The window follows the system's light or dark live where the Windows look is the host's
        // own; a scene (`app_dark`) and the macOS look keep the app's own choice.
        let dark = if HOST_IS_WINDOWS && look != Look::Windows { sys.dark } else { app_dark };
        let contrast = if windows { forced_contrast.or(sys.contrast) } else { None };
        let mica = windows && contrast.is_none() && !sys.reduced_transparency && sys.backdrop;
        let system_accent = (sys.accent != SystemAccent::DEFAULT.accent(sys.dark)).then_some(sys.accent);
        HostLook { look, dark, contrast, mica, system_accent }
    }

    /// The facts for a look and a scheme alone (tests, scenes): no contrast theme, no Mica.
    pub fn new(look: Look, dark: bool) -> HostLook {
        HostLook { look, dark, contrast: None, mica: false, system_accent: None }
    }

    /// Whether the Windows look is drawn.
    pub fn windows(&self) -> bool {
        self.look.is_windows()
    }

    /// The window's theme: the macOS one as ever, or the Windows neutrals, or the contrast theme.
    pub fn theme(&self) -> Theme {
        let base = tok::theme(self.dark);
        if !self.windows() {
            return base;
        }
        if let Some(c) = &self.contrast {
            return Theme {
                bg: c.window,
                card: c.window,
                card_border: c.text,
                text: c.text,
                text_secondary: c.text,
                separator: c.text,
                control_track: c.button,
                control_off: c.button,
                indicator: c.highlight,
                knob: c.button_text,
                hover: c.highlight.alpha(0.5),
                press: c.highlight,
                shadow: Color::TRANSPARENT,
                shadow_soft: Color::TRANSPARENT,
                edge: Color::TRANSPARENT,
                knob_shadow: Color::TRANSPARENT,
            };
        }
        let d = self.dark;
        Theme {
            bg: neutrals::BASE.get(d),
            card: neutrals::FLYOUT.get(d),
            card_border: neutrals::STROKE.get(d),
            text: neutrals::TEXT.get(d),
            text_secondary: neutrals::TEXT_SECONDARY.get(d),
            separator: neutrals::STROKE.get(d),
            control_track: neutrals::CONTROL.get(d),
            control_off: if d { neutrals::CONTROL.get(d) } else { neutrals::TEXT_TERTIARY.get(d).alpha(0.16) },
            hover: neutrals::HOVER.get(d),
            press: neutrals::PRESS.get(d),
            ..base
        }
    }

    /// Where the accent is meant: primary buttons, the selection, checked toggles, links, progress.
    pub fn accent(&self) -> Color {
        if let Some(c) = &self.contrast {
            return c.highlight;
        }
        if !self.windows() {
            return tok::accent(0, true);
        }
        self.windows_accent()
    }

    /// Windows' accent whatever the look: the user's, else Windows 11's default.
    fn windows_accent(&self) -> Color {
        self.system_accent.unwrap_or_else(|| rune::color::hex(if self.dark { ACCENT_DARK } else { ACCENT_LIGHT }).unwrap_or(Color::WHITE))
    }

    /// Text and icons on the accent.
    pub fn on_accent(&self) -> Color {
        match &self.contrast {
            Some(c) => c.highlight_text,
            None if self.windows() => neutrals::TEXT_ON_ACCENT.get(self.dark),
            None => Color::WHITE,
        }
    }

    /// The window's own fill: nothing under Mica (the material shows), else the base color.
    pub fn window_fill(&self) -> Color {
        if self.mica { Color::TRANSPARENT } else { self.theme().bg }
    }

    /// The device list's and title band's fill: on Mica itself under Windows, as the macOS look
    /// draws its pane tone.
    pub fn list_fill(&self, t: Theme) -> Color {
        if !self.windows() { t.card } else { self.window_fill() }
    }

    /// The stage's and inspector's content layer: `LayerFillColorDefault` over the base (over
    /// Mica, the layer's own alpha lets the material through), opaque in a contrast theme.
    pub fn content_fill(&self, t: Theme) -> Option<Color> {
        if !self.windows() {
            return None;
        }
        if self.contrast.is_some() {
            return Some(t.bg);
        }
        let layer = neutrals::LAYER.get(self.dark);
        Some(if self.mica { layer } else { over(layer, t.bg) })
    }
}

/// `top` over an opaque `bottom`, in the color's own (sRGB-blended) space.
fn over(top: Color, bottom: Color) -> Color {
    bottom.mix(top.alpha(1.0), top.a).alpha(1.0)
}

thread_local! {
    static FRAME: Cell<Option<HostLook>> = const { Cell::new(None) };
}

/// Makes this frame's facts the ambient ones ([`accent`], [`current`]); the view calls it first.
pub fn begin_frame(h: HostLook) {
    FRAME.with(|f| f.set(Some(h)));
}

/// The facts of the frame being built: the host's own look when no view has begun one.
pub fn current() -> HostLook {
    FRAME.with(Cell::get).unwrap_or_else(|| HostLook::new(Look::Host, true))
}

/// The largest text scale Windows offers (Settings > Accessibility > Text size: 100% to 225%).
const MAX_TEXT_SCALE: f32 = 2.25;

/// The zoom a Windows-look window draws at for the system's text scale (`system`), or a scene's
/// (`forced`): the whole window scales with the text, so a label never outgrows its button or
/// row, and a window too narrow for the panes at that size collapses them as it does when
/// narrow. The macOS look and the scale 1 are unzoomed.
pub fn text_zoom(windows: bool, system: f32, forced: Option<f32>) -> f32 {
    let k = forced.unwrap_or(system);
    if windows && k.is_finite() { k.clamp(1.0, MAX_TEXT_SCALE) } else { 1.0 }
}

/// The accent for what the view means as the accent, in the frame being built.
pub fn accent() -> Color {
    current().accent()
}

/// The text on [`accent`].
pub fn on_accent() -> Color {
    current().on_accent()
}

/// Whether the window's controls behave as Windows' (#2021, `docs/design/desktop-windows.md`
/// "Controls"): the Windows look is drawn, or the frame is Windows' (the host, a scene emulating
/// it, or a test's `as_host`). Dialog buttons then come in Windows' order with Return on the
/// default button, and focus shows as Windows' focus rectangle.
pub fn windows_controls() -> bool {
    current().windows() || crate::window_frame::host() == crate::host_terms::Host::Windows
}

/// A dialog's primary button fill: Windows' accent under the Windows controls, the same switch as
/// the dialog's layer, order and corners ([`windows_controls`], #2401), so a Windows frame drawn in
/// the macOS look still gets a whole Windows dialog; `mac` (macOS's blue as that dialog draws it)
/// otherwise. A contrast theme's highlight wins, as it does for [`accent`].
pub fn dialog_accent(mac: Color) -> Color {
    let h = current();
    match &h.contrast {
        Some(c) => c.highlight,
        None if windows_controls() => h.windows_accent(),
        None => mac,
    }
}

/// A control's corner radius: Windows' 4 pt under the Windows controls (#2021,
/// `docs/design/desktop-windows.md` "Dialogs, focus and controls"), Rune's small radius on macOS
/// as ever. Dialogs and flyouts are 8 pt on both (`radius::MD`).
pub fn control_radius() -> f32 {
    if windows_controls() { 4.0 } else { tok::radius::SM }
}

/// Windows' focus visual for `h`, as `Cx::focus_ring` takes it: the two-stroke rectangle's 2-pt
/// outer stroke in the primary text color, 1 pt outside the control so the gap shows the surface
/// under it (the base color, standing in for the 1-pt inner stroke). `None` keeps Rune's default,
/// AppKit's ring, as the macOS look always drew it. Like any default ring it shows only after
/// keyboard navigation, as Windows shows its own.
pub fn focus_visual(h: &HostLook, windows: bool) -> Option<(f32, f32, Color)> {
    windows.then(|| (2.0, 1.0, h.theme().text))
}

/// Sets this frame's focus ring ([`focus_visual`]) on a window's `cx`, after its view began the
/// frame ([`begin_frame`]); nothing outside the Windows controls.
pub fn apply_focus_visual<S>(cx: &mut Cx<S>) {
    if let Some((width, offset, color)) = focus_visual(&current(), windows_controls()) {
        cx.focus_ring(width, offset, color);
    }
}

/// The Mica request for the main window and Settings: Rune applies it on Windows 11 22H2 and
/// later, on a transparent DirectComposition window, and keeps no backdrop elsewhere.
pub fn backdrop() -> rune::WindowBackdrop {
    if cfg!(windows) { rune::WindowBackdrop::Mica } else { rune::WindowBackdrop::None }
}

/// The window options Mica needs: transparent, on Windows.
pub fn options(options: Option<rune::WindowOptions>) -> Option<rune::WindowOptions> {
    if cfg!(windows) { Some(options.unwrap_or_default().transparent(true)) } else { options }
}

/// The main window's Mica: the backdrop and the transparent window it needs.
pub fn configure(app: rune::App<State>, opened_at: Option<rune::WindowOptions>) -> rune::App<State> {
    let app = app.window_backdrop(backdrop());
    match options(opened_at) {
        Some(o) => app.window_options(o),
        None => app,
    }
}

/// Keeps the app's own scheme where the system's is the truth: on the Windows host the window
/// is dark or light as Windows says, so what reads `State::dark` (the pop-outs, the overlays)
/// follows it. `dark` is `Cx::system_dark()` as the last view read it ([`begin_frame`]).
pub fn follow_system(s: &mut State) -> bool {
    if !HOST_IS_WINDOWS || look_of(s) == Look::Windows {
        return false;
    }
    let dark = current().dark;
    let changed = s.dark != dark;
    s.dark = dark;
    changed
}

/// The high-contrast black theme's colors, as Windows reports them (`COLOR_WINDOW` and the rest).
fn contrast_black() -> SystemContrast {
    let c = |h: &str| rune::color::hex(h).unwrap_or(Color::BLACK);
    SystemContrast {
        window: c("#000000"),
        text: c("#FFFFFF"),
        highlight: c("#1AEBFF"),
        highlight_text: c("#000000"),
        disabled: c("#3FF23F"),
        button: c("#000000"),
        button_text: c("#FFFFFF"),
        link: c("#FFFF00"),
    }
}

/// The Windows look's demo, dark: the solid base where no Mica shows (a headless run has none),
/// under Windows' frame (#2017): the title band with no traffic-light inset and the caption
/// buttons at its right (stand-ins off Windows; `crate::window_frame::stand_in_caption`).
fn windows_main_scene(s: &mut State) {
    crate::demo(s);
    s.settings_ui.look = Look::Windows;
    s.settings_ui.frame = Some(crate::host_terms::Host::Windows);
}

fn windows_main_light_scene(s: &mut State) {
    windows_main_scene(s);
    s.dark = false;
}

/// The Windows look under a high-contrast theme: the system's colors, no backdrop.
fn windows_high_contrast_scene(s: &mut State) {
    windows_main_scene(s);
    s.settings_ui.contrast = Some(contrast_black());
}

/// `scene` under the Windows look and Windows' frame, as `windows-main` draws them.
pub(crate) fn as_windows(s: &mut State, scene: fn(&mut State)) {
    scene(s);
    s.settings_ui.look = Look::Windows;
    s.settings_ui.frame = Some(crate::host_terms::Host::Windows);
}

/// `windows-context-menu` (#2021): a device row's menu, as a right click, Shift+F10 or the Menu
/// key opens it, under the Windows look.
fn windows_context_menu_scene(s: &mut State) {
    as_windows(s, crate::device_menu::row_menu_scene);
}

/// `windows-dialog` (#2021): Delete's confirmation under the Windows look: the buttons in Windows'
/// order.
fn windows_dialog_scene(s: &mut State) {
    as_windows(s, crate::device_menu::confirm_scene);
}

/// `windows-menu-open` (#2018): View opened from the keyboard (F10, then Alt+V): access keys
/// underlined, the panes' checked states, shortcuts in Windows' spelling.
fn windows_menu_open_scene(s: &mut State) {
    windows_main_scene(s);
    crate::menubar::open_menu(s, 1, true);
}

/// `windows-settings` (#2017, #2020): the Settings pages under the Windows look, drawn over the
/// main window as every headless Settings scene is (the native window's band is Windows-only).
fn windows_settings_scene(s: &mut State) {
    as_windows(s, crate::settings_window::scene);
}

/// `windows-text-150` and `windows-text-225` (#2020): the main window at Windows' text size 150%
/// and 225%, over the Tools pane.
fn windows_text_scene(s: &mut State, scale: f32) {
    windows_main_scene(s);
    s.settings_ui.text_scale = Some(scale);
}

fn windows_text_150_scene(s: &mut State) {
    windows_text_scene(s, 1.5);
}

fn windows_text_225_scene(s: &mut State) {
    windows_text_scene(s, 2.25);
}

/// `windows-pane-<pane>` (#2020): one pane's dark scene under the Windows look.
macro_rules! windows_panes {
    ($($pane:ident $id:literal),* $(,)?) => {
        [$((concat!("windows-pane-", $id), (|s| as_windows(s, |s| crate::sidebar::scene(s, crate::sidebar::PaneId::$pane, false, true))) as fn(&mut State))),*]
    };
}

/// The Windows look of every inspector pane and page.
pub static PANE_SCENES: [crate::Scene; 19] = windows_panes![
    Tools "tools",
    Logs "logs",
    Network "network",
    Storage "storage",
    Processes "processes",
    Preferences "preferences",
    Database "database",
    Certificates "certificates",
    Memory "memory",
    Camera "camera",
    Tooling "tooling",
    Recordings "recordings",
    Performance "performance",
    CameraSources "camera-sources",
    Events "events",
    Storyboard "storyboard",
    Failures "failures",
    Navigation "navigation",
    Accessibility "accessibility",
];

/// The Windows 11 look of the main window (#2019) and the scenes of
/// `docs/design/desktop-windows.md`. Render them with `SIMEE_LOOK=windows` so the Fluent icons and
/// Selawik are installed too (`type_ramp::apply` reads it once at start).
pub static SCENES: &[crate::Scene] = &[
    ("windows-context-menu", windows_context_menu_scene),
    ("windows-dialog", windows_dialog_scene),
    ("windows-high-contrast", windows_high_contrast_scene),
    ("windows-main", windows_main_scene),
    ("windows-main-light", windows_main_light_scene),
    ("windows-menu-open", windows_menu_open_scene),
    ("windows-settings", windows_settings_scene),
    ("windows-text-150", windows_text_150_scene),
    ("windows-text-225", windows_text_225_scene),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb(c: Color) -> String {
        c.hex()
    }

    /// #2021: Windows' focus rectangle, in the text color of the look's scheme or contrast theme;
    /// none (Rune's AppKit ring) for the macOS controls.
    #[test]
    fn the_windows_focus_visual_is_a_two_point_text_colored_rectangle() {
        for dark in [true, false] {
            let h = HostLook::new(Look::Windows, dark);
            assert_eq!(focus_visual(&h, true), Some((2.0, 1.0, neutrals::TEXT.get(dark))));
            assert_eq!(focus_visual(&HostLook::new(Look::Host, dark), false), None);
        }
    }

    /// #2020: the Windows look zooms with Windows' text size, 100% to 225%; the macOS look never.
    #[test]
    fn the_text_zoom_follows_windows_text_size_within_its_range() {
        assert_eq!(text_zoom(true, 1.0, None), 1.0);
        assert_eq!(text_zoom(true, 1.5, None), 1.5);
        assert_eq!(text_zoom(true, 3.0, None), 2.25);
        assert_eq!(text_zoom(true, 0.5, None), 1.0);
        assert_eq!(text_zoom(true, f32::NAN, None), 1.0);
        assert_eq!(text_zoom(true, 1.0, Some(2.25)), 2.25, "a scene's scale beats the system's");
        assert_eq!(text_zoom(false, 2.0, Some(1.5)), 1.0);
    }

    /// #2020: a scene exists for every inspector pane, and for the two text sizes.
    #[test]
    fn the_windows_look_has_a_scene_per_pane_and_per_text_size() {
        let names: Vec<_> = SCENES.iter().chain(PANE_SCENES.iter()).map(|(n, _)| *n).collect();
        for n in ["windows-text-150", "windows-text-225", "windows-pane-tools", "windows-pane-logs", "windows-pane-storyboard"] {
            assert!(names.contains(&n), "{n}");
        }
        assert_eq!(PANE_SCENES.len(), 19);
    }

    #[test]
    fn simee_look_windows_chooses_the_windows_look() {
        assert_eq!(Look::parse(Some("windows")), Look::Windows);
        assert_eq!(Look::parse(Some(" Windows ")), Look::Windows);
        assert_eq!(Look::parse(Some("macos")), Look::Host);
        assert_eq!(Look::parse(None), Look::Host);
    }

    #[test]
    fn the_macos_look_is_runes_theme_unchanged() {
        for dark in [true, false] {
            let h = HostLook::new(Look::Host, dark);
            assert_eq!(h.theme().bg, tok::theme(dark).bg);
            assert_eq!(h.theme().card, tok::theme(dark).card);
            assert_eq!(h.accent(), tok::accent(0, true));
            assert_eq!(h.content_fill(h.theme()), None);
        }
    }

    #[test]
    fn the_windows_neutrals_are_the_designs_table() {
        let light = HostLook::new(Look::Windows, false).theme();
        let dark = HostLook::new(Look::Windows, true).theme();
        assert_eq!(srgb(light.bg), "#f3f3f3ff");
        assert_eq!(srgb(dark.bg), "#202020ff");
        assert_eq!(srgb(light.text), "#000000e4");
        assert_eq!(srgb(dark.text), "#ffffffff");
        assert_eq!(srgb(light.text_secondary), "#0000009e");
        assert_eq!(srgb(dark.text_secondary), "#ffffffc5");
        assert_eq!(srgb(light.separator), "#0000000f");
        assert_eq!(srgb(dark.separator), "#ffffff12");
        assert_eq!(srgb(dark.hover), "#ffffff0f");
        assert_eq!(srgb(light.press), "#00000006");
        assert_eq!(srgb(neutrals::LAYER.get(true)), "#3a3a3a4c");
        assert_eq!(srgb(neutrals::SMOKE.get(false)), "#0000004d");
        assert_eq!(srgb(neutrals::TEXT_DISABLED.get(true)), "#ffffff5d");
    }

    #[test]
    fn the_accent_is_windows_default_where_rune_reports_none() {
        assert_eq!(srgb(HostLook::new(Look::Windows, false).accent()), "#005fb8ff");
        assert_eq!(srgb(HostLook::new(Look::Windows, true).accent()), "#60cdffff");
        assert_eq!(srgb(HostLook::new(Look::Windows, false).on_accent()), "#ffffffff");
        assert_eq!(srgb(HostLook::new(Look::Windows, true).on_accent()), "#000000ff");
        let mine = rune::color::hex("#ff00ff").unwrap();
        let h = HostLook { system_accent: Some(mine), ..HostLook::new(Look::Windows, true) };
        assert_eq!(h.accent(), mine, "the user's accent, as Rune reads it, wins");
    }

    /// #2005: the accent Rune reports (`Cx::accent`, the user's on Windows since
    /// anomalyco/rune#3875) is the one the Windows look draws with, in either scheme; Rune's
    /// fallback (macOS's blue, as a headless run reports) keeps Windows' default.
    #[test]
    fn the_windows_look_draws_with_the_accent_rune_reports() {
        use rune::{Env, Runtime};
        // Rune answers for the system's appearance, which the scene's scheme matches here as the
        // Windows host's window does (it follows the system's light or dark).
        let frame = |scene: fn(&mut State), accent: Option<SystemAccent>| {
            let mut st = crate::init();
            scene(&mut st);
            let dark = st.dark;
            let mut rt = Runtime::new(st, crate::view::view, (1340.0, 870.0), Env::new(dark, 1.0));
            if let Some(a) = accent {
                rt.set_system_accent(a);
            }
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            current().accent()
        };
        let light = rune::color::hex("#8a3ffc").unwrap();
        let dark = rune::color::hex("#d4bbff").unwrap();
        let user = SystemAccent::new(light, dark);
        assert_eq!(frame(windows_main_scene, Some(user)), dark);
        assert_eq!(frame(windows_main_light_scene, Some(user)), light);
        assert_eq!(srgb(frame(windows_main_scene, None)), "#60cdffff", "Rune's fallback: Windows' default");
        assert_eq!(srgb(frame(windows_main_light_scene, None)), "#005fb8ff");
    }

    /// #2008: the design doc's scenes draw what it says they show, under the Windows look and
    /// Windows' frame: the row menu, the confirmation, View open from the keyboard, Settings.
    #[test]
    fn the_design_docs_scenes_draw_their_subject_in_the_windows_look() {
        use rune::{Env, Runtime};
        for (scene, key) in [
            (windows_context_menu_scene as fn(&mut State), "device-menu"),
            (windows_dialog_scene, "confirm-sheet"),
            (windows_menu_open_scene, crate::menubar::MENU_KEY),
            (windows_settings_scene, "settings-frame"),
        ] {
            let mut st = crate::init();
            scene(&mut st);
            assert_eq!(st.settings_ui.look, Look::Windows, "{key}");
            assert_eq!(st.settings_ui.frame, Some(crate::host_terms::Host::Windows), "{key}");
            let mut rt = Runtime::new(st, crate::view::view, (1340.0, 870.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
            assert!(keys.iter().any(|k| k == key), "{key} is drawn");
            assert!(
                keys.iter().any(|k| k == "caption-stand-in") == (crate::host_terms::HOST != crate::host_terms::Host::Windows),
                "{key}: Windows' caption buttons"
            );
        }
    }

    #[test]
    fn a_contrast_theme_draws_with_the_system_colors_only() {
        let sc = contrast_black();
        let h = HostLook { contrast: Some(sc), mica: false, ..HostLook::new(Look::Windows, false) };
        let t = h.theme();
        assert_eq!((t.bg, t.text, t.card_border), (sc.window, sc.text, sc.text));
        assert_eq!(h.accent(), sc.highlight, "the accent becomes highlight");
        assert_eq!(h.on_accent(), sc.highlight_text);
        assert_eq!(h.window_fill(), sc.window, "opaque: no backdrop");
        assert_eq!(h.content_fill(t), Some(sc.window));
        assert_eq!(t.shadow.a, 0.0);
    }

    #[test]
    fn mica_leaves_the_window_and_list_transparent_and_the_stage_on_the_layer() {
        let h = HostLook { mica: true, ..HostLook::new(Look::Windows, true) };
        let t = h.theme();
        assert_eq!(h.window_fill(), Color::TRANSPARENT);
        assert_eq!(h.list_fill(t), Color::TRANSPARENT);
        assert_eq!(h.content_fill(t), Some(neutrals::LAYER.get(true)));
        let solid = HostLook::new(Look::Windows, true);
        assert_eq!(solid.window_fill(), t.bg, "no Mica: the solid base");
        let stage = solid.content_fill(t).expect("a layer");
        assert_eq!(stage.a, 1.0, "the fallback layer is opaque");
        assert_ne!(stage, t.bg);
    }

    #[test]
    fn mica_is_requested_on_windows_only() {
        assert_eq!(backdrop() == rune::WindowBackdrop::Mica, cfg!(windows));
        assert_eq!(options(None).is_some_and(|o| o.transparent), cfg!(windows));
    }

    #[test]
    fn the_ambient_frame_is_what_the_view_began() {
        begin_frame(HostLook::new(Look::Windows, false));
        assert_eq!(srgb(accent()), "#005fb8ff");
        begin_frame(HostLook::new(Look::Windows, true));
        assert_eq!(srgb(accent()), "#60cdffff");
    }

    /// The scenes through the real view: the window under the Windows look is the base color
    /// (no Mica headless), the stage is the opaque layer over it, the primary button is the
    /// accent's default, and the contrast scene is the system's ground; the macOS look
    /// is untouched.
    #[test]
    fn the_windows_scenes_draw_the_windows_look() {
        use rune::{Env, Runtime};
        let fill = |scene: fn(&mut State), key: &str| {
            let mut st = crate::init();
            scene(&mut st);
            let mut rt = Runtime::new(st, crate::view::view, (1340.0, 870.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.fill)
        };
        let dark = HostLook::new(Look::Windows, true);
        let light = HostLook::new(Look::Windows, false);
        assert_eq!(fill(windows_main_scene, "window"), Some(dark.theme().bg));
        assert_eq!(fill(windows_main_scene, "stage"), dark.content_fill(dark.theme()));
        assert_eq!(fill(windows_main_light_scene, "window"), Some(light.theme().bg));
        assert_eq!(fill(windows_main_light_scene, "stage"), light.content_fill(light.theme()));
        assert_eq!(fill(windows_high_contrast_scene, "window"), Some(contrast_black().window));
        assert_eq!(fill(windows_high_contrast_scene, "stage"), Some(contrast_black().window));
        assert_eq!(fill(crate::demo, "window"), Some(tok::theme(true).bg), "the macOS look is as it was");
    }
}
