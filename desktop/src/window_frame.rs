//! Each window's frame per host (#2017, docs/design/desktop-windows.md "Window frame").
//!
//! - **macOS:** the content runs under a transparent titlebar ([`crate::panes::CHROME`]), the
//!   traffic lights sit in simee's 40-pt top area, and only `.window_drag()` areas move the window.
//! - **Windows:** Rune takes the native title bar away (`App::titlebar`) and simee's top area is
//!   the title band, 48 pt tall (Windows' tall title bar; the design's default, owner to
//!   confirm). Rune draws minimize, maximize and close over the band's trailing
//!   [`CAPTION_W`] each and answers maximize as `HTMAXBUTTON`, so Snap Layouts show on hover;
//!   the band's `.window_drag()` areas answer `HTCAPTION` (a press drags, a double click
//!   maximizes, a right click opens the window menu). No traffic-light inset.
//! - **Linux:** the native frame stays, and the top area is a plain row.
//!
//! The choices are data on [`Host`] so a test on any build pins each host's (`as_host` in
//! `shortcut_label.rs` picks the host a test's view sees, [`host`]).

use rune::{App, Chrome, ChromeInsets, Titlebar};

use crate::host_terms::Host;

/// A caption button's width on Windows: Rune's (and Windows' and Electron's) 46 pt.
pub const CAPTION_W: f32 = Titlebar::CAPTION_BUTTON_WIDTH;

/// How many caption buttons a resizable window has on Windows: minimize, maximize and close.
pub const CAPTION_BUTTONS: f32 = 3.0;

/// The host whose frame a view lays out for: this build's, or in a test the one `as_host` set.
pub fn host() -> Host {
    crate::shortcut_label::host()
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
}
