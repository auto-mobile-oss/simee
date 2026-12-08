//! Each window's frame per host (#2017, docs/design/desktop-windows.md "Window frame").
//!
//! - **macOS:** the content runs under a transparent titlebar ([`crate::panes::CHROME`]), the
//!   traffic lights sit in simee's 40-pt top area, and only `.window_drag()` areas move the window.
//! - **Windows:** Rune takes the native title bar away (`App::titlebar`) and simee's top area is
//!   the title band, 48 pt tall (Windows' tall title bar; the design's default, owner to
//!   confirm). Rune draws minimize, maximize and close over the band's trailing
//!   [`CAPTION_W`] each and answers maximize as `HTMAXBUTTON`, so Snap Layouts show on hover;
//!   the band's `.window_drag()` areas answer `HTCAPTION` (a press drags, a double click
//!   maximizes, a right click opens the window menu). No traffic-light inset: simee's icon at the left.
//! - **Linux:** the native frame stays, and the top area is a plain row.
//!
//! The choices are data on [`Host`] so a test on any build pins each host's (`as_host` in
//! `shortcut_label.rs` picks the host a test's view sees, [`host`]).

use std::cell::Cell;

use rune::{App, Chrome, ChromeInsets, Color, El, Icon, Titlebar, el, row};

use crate::host_terms::Host;

/// A caption button's width on Windows: Rune's (and Windows' and Electron's) 46 pt.
pub const CAPTION_W: f32 = Titlebar::CAPTION_BUTTON_WIDTH;

/// How many caption buttons a resizable window has on Windows: minimize, maximize and close.
pub const CAPTION_BUTTONS: f32 = 3.0;

/// The stand-in caption glyphs ([`stand_in_caption`]): Windows 11's 10-px symbols, one-pixel strokes.
static MINIMIZE: Icon = Icon {
    name: "simee-caption-minimize",
    view: 10.0,
    body: r#"<path d="M0 5.5h10" fill="none" stroke="currentColor" stroke-width="1"/>"#,
};
static MAXIMIZE: Icon = Icon {
    name: "simee-caption-maximize",
    view: 10.0,
    body: r#"<rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" stroke-width="1"/>"#,
};
static CLOSE: Icon = Icon {
    name: "simee-caption-close",
    view: 10.0,
    body: r#"<path d="M0 0l10 10M10 0 0 10" fill="none" stroke="currentColor" stroke-width="1"/>"#,
};

/// The app icon at the left of a title band on Windows ([`app_icon`]): simee's own, in color.
static APP_ICON_SVG: Icon = Icon::svg("simee-app-icon", include_str!("../../assets/brand/simee-icon.svg"));

/// The app icon's size and its inset from the window's left edge on Windows: Windows' 16-px small
/// icon, 16 in, as Windows 11's title bars place it.
pub const APP_ICON: (f32, f32) = (16.0, 16.0);

/// One frame's facts about the window's frame, ambient while a view builds ([`begin_frame`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Frame {
    /// The host a scene draws the frame of (`windows-main`, `windows-popout`); `None` is this
    /// build's (or a test's `as_host`).
    emulated: Option<Host>,
    /// What the window reports its controls take (`Cx::chrome_insets`).
    insets: ChromeInsets,
}

thread_local! {
    static FRAME: Cell<Frame> = Cell::new(Frame::default());
}

/// Makes this frame's facts the ambient ones ([`host`], [`trailing`]): the host a scene emulates
/// (`None`: this build's) and what the window reports its controls take. The main window's view
/// and a pop-out's call it first.
pub fn begin_frame(emulated: Option<Host>, insets: ChromeInsets) {
    FRAME.with(|f| f.set(Frame { emulated, insets }));
}

/// The host whose frame a view lays out for: the one a scene emulates, else this build's, or in a
/// test the one `as_host` set.
pub fn host() -> Host {
    FRAME.with(Cell::get).emulated.unwrap_or_else(crate::shortcut_label::host)
}

/// Whether the frame drawn is another host's (a scene's), so Rune draws no caption buttons and
/// [`stand_in_caption`] draws them instead.
fn emulated_windows() -> bool {
    FRAME.with(Cell::get).emulated == Some(Host::Windows) && crate::host_terms::HOST != Host::Windows
}

/// What the band's leading edge keeps clear on [`host`]: the traffic lights' room as the window
/// reports it (`Cx::titlebar_inset`, `reported`) on macOS and Linux, as ever; on Windows, which
/// has no traffic lights (a scene emulating Windows on a Mac ignores the Mac's), the app icon's
/// room ([`app_icon_room_on`]).
pub fn leading(reported: f32) -> f32 {
    if host() == Host::Windows { app_icon_room_on(Host::Windows) } else { reported }
}

/// What the app icon takes of the band's leading edge on `h` (#2017): on Windows its inset, its
/// size and 8 pt more, so the band's first control or title, [`crate::panes::TOGGLE_INSET`] further
/// in, starts 16 pt past the icon (Windows' gap between the icon and the title); none on macOS and
/// Linux, whose frames show no icon in the band.
pub const fn app_icon_room_on(h: Host) -> f32 {
    match h {
        Host::Windows => APP_ICON.0 + APP_ICON.1 + 8.0,
        Host::Macos | Host::Linux => 0.0,
    }
}

/// What the band's leading edge keeps clear on `h`, as [`leading`] gives it for a window that
/// reports `h`'s frame ([`leading_on`]): the traffic lights' room on macOS, the app icon's on
/// Windows, none on Linux.
#[cfg_attr(not(test), allow(dead_code))]
pub fn band_leading_on(h: Host) -> f32 {
    leading_on(h) + app_icon_room_on(h)
}

/// The app icon at the top-left of the title band on Windows (#2017), real or emulated: simee's
/// icon, [`APP_ICON`] in and centered in the band's height, in color whether or not the window is
/// active (Windows doesn't dim it). A press on it moves the window, as on the band's blank part.
/// Nothing on macOS and Linux.
pub fn app_icon() -> Option<El> {
    if host() != Host::Windows {
        return None;
    }
    let (size, inset) = APP_ICON;
    let h = title_h_on(Host::Windows);
    let icon = el()
        .key("app-icon")
        .w(inset + size)
        .h(h)
        .pl(inset)
        .center_y()
        .child(rune::icon(&APP_ICON_SVG, size).key("app-icon-glyph").label("simee"))
        .pin(Some(0.0), Some(0.0), None, None);
    Some(crate::panes::drag_band(icon))
}

/// What the band's trailing edge keeps clear on `h`, given what the window reports
/// (`Cx::chrome_insets`): on Windows the caption buttons' room as Rune lays them out at the
/// window's scale (139.2 pt at 125%, where three [`CAPTION_W`] under-reserve) whenever Rune draws
/// the titlebar (`insets.height` > 0, so a full-screen window's 0 holds), else [`trailing_on`]'s
/// 138; none on macOS and Linux.
pub fn trailing_with(h: Host, insets: ChromeInsets) -> f32 {
    match h {
        Host::Windows if insets.height > 0.0 => insets.trailing.max(0.0),
        h => trailing_on(h),
    }
}

/// [`trailing_with`] for the frame being built ([`begin_frame`]).
pub fn trailing() -> f32 {
    trailing_with(host(), FRAME.with(Cell::get).insets)
}

/// The caption buttons a scene emulating Windows on another host draws itself (Rune draws its own
/// only on Windows): minimize, maximize and close at the band's top-right, inert, [`CAPTION_W`]
/// each and the band's height. Nothing on a real host.
pub fn stand_in_caption(glyph: Color) -> Option<El> {
    if !emulated_windows() {
        return None;
    }
    let h = title_h_on(Host::Windows);
    let cell = |key: &'static str, glyph_icon: &'static Icon| {
        el().key(key).w(CAPTION_W).min_w(CAPTION_W).h(h).center().child(rune::icon(glyph_icon, 10.0).color(glyph))
    };
    let (minimize, maximize, close) = (
        cell("caption-stand-in-minimize", &MINIMIZE),
        cell("caption-stand-in-maximize", &MAXIMIZE),
        cell("caption-stand-in-close", &CLOSE),
    );
    Some(row().key("caption-stand-in").h(h).child(minimize).child(maximize).child(close).pin(None, Some(0.0), Some(0.0), None))
}

/// The ink an inactive window's title band takes on `h` (#2017): Windows 11 dims an inactive
/// window's title text and caption glyphs, to `TextFillColorTertiary` in the Windows neutrals and
/// to the system's disabled text (`GrayText`) under a contrast theme. `None` keeps the band's own
/// ink: an active window, and macOS and Linux, whose frames show the window's state themselves.
pub fn inactive_ink(h: Host, focused: bool, dark: bool, contrast: Option<rune::SystemContrast>) -> Option<Color> {
    if h != Host::Windows || focused {
        return None;
    }
    Some(contrast.map_or_else(|| crate::host_look::neutrals::TEXT_TERTIARY.get(dark), |c| c.disabled))
}

/// The title band's height on `h`: 48 pt on Windows (its tall title bar, for a band with
/// interactive content), 40 pt elsewhere (macOS's top area, and Linux's row under its native
/// frame).
pub const fn title_h_on(h: Host) -> f32 {
    match h {
        Host::Windows => 48.0,
        Host::Macos | Host::Linux => 40.0,
    }
}

/// Whether simee's top area is the window's title band on `h`, so its empty parts move the
/// window (`.window_drag()`): macOS and Windows. Linux keeps its native frame's caption.
pub const fn draws_band(h: Host) -> bool {
    matches!(h, Host::Macos | Host::Windows)
}

/// The frame `App::chrome` asks for on `h`: macOS's [`crate::panes::CHROME`], unchanged on
/// macOS and Linux (which ignores it); on Windows the same with no traffic lights, so nothing
/// reports a leading inset for them.
pub const fn chrome_on(h: Host) -> Chrome {
    match h {
        Host::Windows => Chrome { traffic_lights: None, ..crate::panes::CHROME },
        Host::Macos | Host::Linux => crate::panes::CHROME,
    }
}

/// The titlebar Rune draws in place of the native one on `h`: Windows only, [`title_h_on`] tall,
/// with its caption buttons. macOS gets its frame from [`chrome_on`] and Linux keeps its own.
pub const fn titlebar_on(h: Host) -> Option<Titlebar> {
    match h {
        Host::Windows => Some(Titlebar::new(title_h_on(h))),
        Host::Macos | Host::Linux => None,
    }
}

/// What the traffic lights take of the band's leading edge on `h`: macOS's inset, none elsewhere.
#[cfg_attr(not(test), allow(dead_code))]
pub fn leading_on(h: Host) -> f32 {
    match h {
        Host::Macos => crate::panes::CHROME.titlebar_inset(),
        Host::Windows | Host::Linux => 0.0,
    }
}

/// What the caption buttons take of the band's trailing edge on `h`: three [`CAPTION_W`] on
/// Windows, none elsewhere. The band's own controls keep clear of it.
pub const fn trailing_on(h: Host) -> f32 {
    match h {
        Host::Windows => CAPTION_BUTTONS * CAPTION_W,
        Host::Macos | Host::Linux => 0.0,
    }
}

/// What a headless runtime should report for `h`'s window (`Runtime::set_chrome_insets`), as the
/// real window does: the traffic lights' or the caption buttons' room, and the height of the
/// titlebar Rune draws (none on macOS, whose frame is the chrome's).
#[cfg_attr(not(test), allow(dead_code))]
pub fn insets_on(h: Host) -> ChromeInsets {
    let mut insets = ChromeInsets::default();
    insets.leading = leading_on(h);
    insets.trailing = trailing_on(h);
    insets.height = titlebar_on(h).map_or(0.0, |t| t.height());
    insets
}

/// `app` with this build's frame: [`chrome_on`], and on Windows [`titlebar_on`]. The main window,
/// the pop-outs and their scenes open through here.
pub fn apply<S: 'static>(app: App<S>) -> App<S> {
    let h = crate::host_terms::HOST;
    let app = app.chrome(chrome_on(h));
    match titlebar_on(h) {
        Some(titlebar) => app.titlebar(titlebar),
        None => app,
    }
}

/// Test support: `rt` reports `h`'s frame as `h`'s window does (the traffic lights' or the caption
/// buttons' room).
#[cfg(test)]
pub(crate) fn report<S>(rt: &mut rune::Runtime<S>, h: Host) {
    rt.set_titlebar_inset(leading_on(h));
    rt.set_chrome_insets(insets_on(h));
}

/// Test support (#2017): in `rt`, a window `w` wide on `h`, every button in the band ends before
/// `h`'s caption buttons, and the blank part of the band `bar` moves the window where simee draws
/// the band (macOS, Windows), while on Linux a press there asks nothing of the window.
#[cfg(test)]
pub(crate) fn assert_band_on<S>(rt: &mut rune::Runtime<S>, h: Host, w: f32, bar: &str) {
    let caption_x = w - trailing_on(h);
    for e in rt.elements().iter().filter(|e| e.role == "button" && e.rect[1] < title_h_on(h) && !e.exiting) {
        assert!(e.rect[0] + e.rect[2] <= caption_x + 0.5, "{h:?}: {:?} is under the caption buttons: {:?}", e.key, e.rect);
    }
    if draws_band(h) {
        crate::panes::assert_top_area_moves_window(rt, bar);
    } else {
        let (x, y) = crate::panes::top_area_blank_point(rt, bar);
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), None, "{h:?} {bar}: the native frame moves the window");
        rt.pointer_up(x, y);
    }
}

/// Test support (#2017): every enabled button in the top area `bar` of `rt` takes its press, so a press
/// on its middle asks nothing of the window (Rune answers only the band's blank parts as
/// `HTCAPTION`). Each press lets go off the band, so it clicks nothing. Returns how many it
/// pressed.
#[cfg(test)]
pub(crate) fn assert_band_controls_take_presses<S>(rt: &mut rune::Runtime<S>, bar: &str) -> usize {
    let all = rt.elements();
    let band = all.iter().find(|e| e.key.as_deref() == Some(bar)).unwrap_or_else(|| panic!("{bar} is on screen")).rect;
    let inside = |r: [f32; 4]| {
        r[0] >= band[0] - 0.5 && r[0] + r[2] <= band[0] + band[2] + 0.5 && r[1] >= band[1] - 0.5 && r[1] + r[3] <= band[1] + band[3] + 0.5
    };
    // A dimmed control takes no press (a press there is the band's), so only the enabled.
    let dimmed = dimmed_paths(&serde_json::from_str(&rt.a11y_json()).unwrap_or_default());
    let buttons: Vec<_> = all
        .iter()
        .filter(|e| e.role == "button" && !dimmed.contains(&e.path) && !e.exiting && inside(e.rect))
        .map(|e| (e.key.clone(), e.rect))
        .collect();
    let away = band[1] + band[3] + 200.0;
    for (key, r) in &buttons {
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), None, "{bar}: {key:?} takes its press, it doesn't move the window: {r:?}");
        rt.pointer_move(x, away);
        rt.pointer_up(x, away);
        assert_eq!(rt.take_titlebar_action(), None, "{bar}: {key:?}");
    }
    buttons.len()
}

/// Test support: the paths of every node the accessibility tree (`Runtime::a11y_json`) marks
/// disabled.
#[cfg(test)]
fn dimmed_paths(v: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    match v {
        serde_json::Value::Object(m) => {
            if m.get("dis").and_then(serde_json::Value::as_bool) == Some(true)
                && let Some(p) = m.get("p").and_then(serde_json::Value::as_str)
            {
                out.push(p.to_owned());
            }
            m.values().for_each(|c| out.extend(dimmed_paths(c)));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|c| out.extend(dimmed_paths(c))),
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::{CHROME, TRAFFIC_LIGHTS};

    /// macOS's frame is what it was before #2017: content under a transparent titlebar, drag
    /// regions only, the traffic lights 16 in and centered in a 40-pt top area, no Rune titlebar.
    #[test]
    fn macos_keeps_its_frame() {
        let h = Host::Macos;
        assert_eq!(title_h_on(h), 40.0);
        assert_eq!(crate::panes::TITLE_H, title_h_on(crate::host_terms::HOST));
        assert_eq!(TRAFFIC_LIGHTS, (16.0, 13.0));
        assert_eq!(CHROME, Chrome { full_size_content: true, traffic_lights: Some((16.0, 13.0)), drag_regions: true });
        assert_eq!(chrome_on(h), CHROME);
        assert_eq!(titlebar_on(h), None, "macOS's frame comes from the chrome alone");
        assert_eq!(leading_on(h), CHROME.titlebar_inset());
        assert!(leading_on(h) > 0.0, "the traffic lights take the leading edge");
        assert_eq!(trailing_on(h), 0.0);
        assert!(draws_band(h));
    }

    /// Windows: a 48-pt Rune titlebar with its caption buttons, no traffic lights and so no
    /// leading inset, the caption buttons' room kept at the trailing edge, and simee's band
    /// moving the window.
    #[test]
    fn windows_draws_its_own_title_band() {
        let h = Host::Windows;
        assert_eq!(title_h_on(h), 48.0);
        let titlebar = titlebar_on(h).expect("a titlebar on Windows");
        assert_eq!(titlebar.height(), 48.0);
        assert!(titlebar.has_controls(), "Rune's caption buttons, so maximize answers HTMAXBUTTON");
        assert_eq!(titlebar.traffic_lights_origin(), None);
        assert_eq!(chrome_on(h).traffic_lights, None);
        assert!(chrome_on(h).drag_regions);
        assert_eq!(leading_on(h), 0.0, "no traffic-light inset");
        assert_eq!(trailing_on(h), 138.0, "minimize, maximize and close at 46 each");
        assert!(draws_band(h));
        let insets = insets_on(h);
        assert_eq!((insets.leading, insets.trailing, insets.height), (0.0, 138.0, 48.0));
    }

    /// Linux keeps its native frame: no Rune titlebar, no insets, and the top area is a row.
    #[test]
    fn linux_keeps_its_native_frame() {
        let h = Host::Linux;
        assert_eq!(titlebar_on(h), None);
        assert!(!draws_band(h));
        assert_eq!((leading_on(h), trailing_on(h)), (0.0, 0.0));
        assert_eq!(insets_on(h).height, 0.0);
    }

    #[test]
    fn as_host_picks_the_frame_a_view_sees() {
        let _h = crate::shortcut_label::as_host(Host::Windows);
        assert_eq!(host(), Host::Windows);
        let _m = crate::shortcut_label::as_host(Host::Macos);
        assert_eq!(host(), Host::Macos);
    }

    /// #2017: the caption buttons' room is what Rune reports where it draws the titlebar (139.2 pt
    /// at 125%, where three 46-pt buttons snap to whole pixels), 0 in full screen, and 138 where
    /// nothing is reported (a headless run with no titlebar); macOS and Linux keep none.
    #[test]
    fn trailing_follows_the_reported_caption_buttons() {
        let at = |trailing: f32, height: f32| {
            let mut i = ChromeInsets::default();
            (i.trailing, i.height) = (trailing, height);
            i
        };
        assert_eq!(trailing_with(Host::Windows, at(139.2, 48.0)), 139.2);
        assert_eq!(trailing_with(Host::Windows, at(0.0, 48.0)), 0.0, "full screen hides them");
        assert_eq!(trailing_with(Host::Windows, at(0.0, 0.0)), 138.0, "nothing reported: three buttons");
        for h in [Host::Macos, Host::Linux] {
            assert_eq!(trailing_with(h, at(139.2, 48.0)), 0.0, "{h:?}");
        }
    }

    /// #2017: a scene emulating Windows' frame lays the band out as Windows does whatever this
    /// build is: no traffic-light inset (though a Mac reports one), 138 pt kept at the right, and
    /// the caption buttons drawn as stand-ins where Rune draws none; a frame with no emulation
    /// draws none.
    #[test]
    fn an_emulated_windows_frame_ignores_the_macs_traffic_lights() {
        begin_frame(Some(Host::Windows), ChromeInsets::default());
        assert_eq!(host(), Host::Windows);
        assert_eq!(leading(CHROME.titlebar_inset()), app_icon_room_on(Host::Windows), "the app icon's room");
        assert_eq!(trailing(), 138.0);
        assert_eq!(crate::panes::title_h(), 48.0, "Windows' band, whatever the build");
        assert_eq!(stand_in_caption(Color::WHITE).is_some(), crate::host_terms::HOST != Host::Windows);
        begin_frame(None, ChromeInsets::default());
        let _m = crate::shortcut_label::as_host(Host::Macos);
        assert_eq!(crate::panes::title_h(), 40.0, "macOS's band");
        assert_eq!(leading(CHROME.titlebar_inset()), CHROME.titlebar_inset());
        assert_eq!(trailing(), 0.0);
        assert!(stand_in_caption(Color::WHITE).is_none());
    }

    /// #2017: an inactive window on Windows dims its band's text and caption glyphs to
    /// `TextFillColorTertiary` (a contrast theme to its disabled text); an active one, and every
    /// window on macOS and Linux, keeps its ink.
    #[test]
    fn an_inactive_windows_band_dims() {
        use crate::host_look::neutrals::TEXT_TERTIARY;
        for dark in [false, true] {
            assert_eq!(inactive_ink(Host::Windows, false, dark, None), Some(TEXT_TERTIARY.get(dark)), "dark {dark}");
            assert_eq!(inactive_ink(Host::Windows, true, dark, None), None, "an active window keeps its ink");
            for h in [Host::Macos, Host::Linux] {
                assert_eq!(inactive_ink(h, false, dark, None), None, "{h:?}'s own frame dims");
            }
        }
        let contrast = rune::SystemContrast {
            window: Color::BLACK,
            text: Color::WHITE,
            highlight: Color::WHITE,
            highlight_text: Color::BLACK,
            disabled: rune::color::hex("#3FF23F").unwrap_or(Color::BLACK),
            button: Color::BLACK,
            button_text: Color::WHITE,
            link: Color::WHITE,
        };
        assert_eq!(inactive_ink(Host::Windows, false, true, Some(contrast)), Some(contrast.disabled));
    }

    /// #2017: `windows-main` with its window inactive dims the stand-in caption glyphs as Windows
    /// dims Rune's (`Cx::caption_color`), and an active one draws them in the theme's text.
    #[test]
    fn the_windows_main_scene_dims_when_inactive() {
        if crate::host_terms::HOST == Host::Windows {
            return; // Rune draws the real buttons there; nothing stands in.
        }
        let scene = crate::host_look::SCENES.iter().find(|(n, _)| *n == "windows-main").expect("windows-main").1;
        let glyph = |rt: &rune::Runtime<crate::State>| {
            let close = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("caption-stand-in-close")).expect("close").path;
            rt.elements().into_iter().find(|e| e.path.starts_with(&close) && e.path != close).map(|e| (e.fill, e.text_color))
        };
        let settle = |rt: &mut rune::Runtime<crate::State>, focused: bool| {
            rt.update(|s, _| s.focused = focused);
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
        };
        let mut rt = mac_reported(scene, (1340.0, 870.0));
        let ink = |g: Option<(Color, Option<Color>)>| g.and_then(|(_, c)| c);
        let active = glyph(&rt);
        assert_eq!(ink(active), Some(crate::host_look::neutrals::TEXT.get(rt.state.dark)), "the theme's text");
        settle(&mut rt, false);
        let dim = crate::host_look::neutrals::TEXT_TERTIARY.get(rt.state.dark);
        assert_eq!(ink(glyph(&rt)), Some(dim), "the glyphs dim");
        settle(&mut rt, true);
        assert_eq!(glyph(&rt), active, "and come back");
    }

    /// #2017: a maximized window on Windows keeps its 48-pt band, its buttons clear of the caption
    /// buttons and its blank part moving the window (Rune starts the client area below the 8-px
    /// border Windows hangs off the display, so nothing in the band is clipped).
    #[test]
    fn a_maximized_windows_band_keeps_its_height() {
        let scene = crate::host_look::SCENES.iter().find(|(n, _)| *n == "windows-main").expect("windows-main").1;
        let size = (1340.0, 870.0);
        let mut rt = mac_reported(scene, size);
        rt.set_maximized(true);
        rt.frame(1.0 / 60.0);
        for bar in ["sidebar-bar", "stage-bar", "inspector-bar"] {
            let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(bar)).map(|e| e.rect).expect(bar);
            assert_eq!((r[1], r[3]), (0.0, 48.0), "{bar}: maximized: {r:?}");
        }
        let _w = crate::shortcut_label::as_host(Host::Windows);
        assert_band_on(&mut rt, Host::Windows, size.0, "stage-bar");
    }

    /// #2017: macOS's and Linux's bands look as they did: no app icon, the traffic lights' room
    /// (macOS) or none (Linux) at the leading edge as the window reports it, and nothing dimmed
    /// when the window is inactive.
    #[test]
    fn macos_and_linux_bands_keep_their_look() {
        begin_frame(None, ChromeInsets::default());
        for h in [Host::Macos, Host::Linux] {
            let _h = crate::shortcut_label::as_host(h);
            assert!(app_icon().is_none(), "{h:?}: no icon in the band");
            assert_eq!(app_icon_room_on(h), 0.0, "{h:?}");
            assert_eq!(band_leading_on(h), leading_on(h), "{h:?}: the traffic lights' room alone");
            assert_eq!(leading(CHROME.titlebar_inset()), CHROME.titlebar_inset(), "{h:?}: what the window reports");
            assert_eq!(inactive_ink(h, false, true, None), None, "{h:?}");
        }
    }

    /// #2017: a Windows band shows simee's icon at its left, 16 pt square, 16 in and centered in
    /// the 48-pt band, in color whatever the window's focus; the list's toggle starts 16 pt past
    /// it, and a press on the icon moves the window as the band's blank part does.
    #[test]
    fn a_windows_band_shows_the_app_icon() {
        let scene = crate::host_look::SCENES.iter().find(|(n, _)| *n == "windows-main").expect("windows-main").1;
        let mut rt = mac_reported(scene, (1340.0, 870.0));
        let find = |rt: &rune::Runtime<crate::State>, k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k));
        let glyph = find(&rt, "app-icon-glyph").expect("the app icon");
        assert_eq!(glyph.rect, [16.0, 16.0, 16.0, 16.0], "16 in, centered in the band");
        let toggle = find(&rt, "sidebar-toggle").expect("the list's toggle").rect;
        assert!((toggle[0] - (32.0 + 16.0)).abs() < 0.5, "16 pt past the icon: {toggle:?}");
        assert_eq!(band_leading_on(Host::Windows), 40.0);
        {
            let _w = crate::shortcut_label::as_host(Host::Windows);
            crate::panes::assert_point_moves_window(&mut rt, "app-icon", (24.0, 24.0));
        }
        rt.update(|s, _| s.focused = false);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let dimmed = find(&rt, "app-icon-glyph").expect("the app icon");
        assert_eq!((dimmed.rect, dimmed.text_color, dimmed.fill), (glyph.rect, glyph.text_color, glyph.fill), "the icon doesn't dim");
    }

    /// The main window under `scene` (`windows-main` and its variants), as a Mac's headless run
    /// reports its frame: the traffic lights' inset, no caption buttons.
    fn mac_reported(scene: fn(&mut crate::State), size: (f32, f32)) -> rune::Runtime<crate::State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::admission::view, size, rune::Env::new(true, 2.0));
        rt.set_titlebar_inset(CHROME.titlebar_inset());
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    /// #2017: `windows-main` draws Windows' title band on any build, as a Windows build does: 48 pt
    /// tall (a Mac's own band is 40), the list's toggle centered in it with no traffic-light
    /// inset, every band button clear of the caption buttons and taking its own presses, the
    /// band's blank part moving the window, and (off Windows) the stand-in caption buttons at the
    /// top-right corner, the band's height.
    #[test]
    fn the_windows_main_scene_draws_the_windows_band() {
        let scene = crate::host_look::SCENES.iter().find(|(n, _)| *n == "windows-main").expect("windows-main").1;
        let size = (1340.0, 870.0);
        let mut rt = mac_reported(scene, size);
        let rect = |rt: &rune::Runtime<crate::State>, k: &str| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).map(|e| e.rect).unwrap_or_else(|| panic!("{k}"))
        };
        let band = 48.0;
        assert_eq!(crate::panes::title_h(), band, "the frame being drawn is Windows'");
        for bar in ["sidebar-bar", "stage-bar", "inspector-bar"] {
            let r = rect(&rt, bar);
            assert_eq!((r[1], r[3]), (0.0, band), "{bar}: Windows' 48-pt band: {r:?}");
        }
        let list = rect(&rt, "sidebar-toggle");
        let lead = band_leading_on(Host::Windows) + crate::panes::TOGGLE_INSET;
        assert!((list[0] - lead).abs() < 0.5, "no traffic-light inset, past the app icon: {list:?}");
        assert!((list[1] + list[3] / 2.0 - band / 2.0).abs() < 0.5, "centered in the band: {list:?}");
        // #2018: the menu bar's titles in the band, clear of the caption buttons.
        let file = rect(&rt, "menubar-title-file");
        assert!(file[1] + file[3] <= band && file[0] + file[2] < size.0 - 138.0, "File in the band: {file:?}");
        if crate::host_terms::HOST != Host::Windows {
            let caption = rect(&rt, "caption-stand-in");
            assert_eq!(caption, [size.0 - 138.0, 0.0, 138.0, band], "at the top-right corner");
            let close = rect(&rt, "caption-stand-in-close");
            assert_eq!(close, [size.0 - CAPTION_W, 0.0, CAPTION_W, band], "close at the corner");
        }
        let _w = crate::shortcut_label::as_host(Host::Windows);
        assert_band_on(&mut rt, Host::Windows, size.0, "stage-bar");
        assert!(assert_band_controls_take_presses(&mut rt, "stage-bar") > 0, "the toolbar's buttons are in the band");
    }
}
