//! Presentation mode (#842, docs/research/presentation-mode.md): the window shows the device's
//! canvas alone. The switch is `State::presenting`, read by `panes::shown` (both panes go),
//! `view::stage` (no toolbar, gutters or status line) and `shot_preview::over` (no thumbnails);
//! ⌘⌥P and View > Presentation Mode are `panes::ViewItem::Presentation`. This module has the
//! headless scenes and the tests.

use crate::{State, bodies};

/// `present`: the demo iPhone, presenting.
fn scene(s: &mut State) {
    crate::demo(s);
    s.presenting = true;
}

/// `present-android`: a Pixel 9, presenting.
fn android(s: &mut State) {
    bodies::android_scene(s);
    s.presenting = true;
}

/// `present-watch`: a Wear OS watch, presenting.
fn watch(s: &mut State) {
    bodies::watch_scene(s);
    s.presenting = true;
}

/// `present-tv`: a TV, presenting.
fn tv(s: &mut State) {
    bodies::tv_scene(s);
    s.presenting = true;
}

pub static SCENES: &[crate::Scene] = &[("present", scene), ("present-android", android), ("present-tv", tv), ("present-watch", watch)];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::ViewItem;
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    fn window(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::shot_preview::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn has(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
    }

    fn cmd_alt(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } }
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..90 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// Everything but the device's screen goes while presenting, and comes back on leaving.
    #[test]
    fn presenting_leaves_the_device_alone_and_leaving_puts_everything_back() {
        let chrome = ["device-list", "pane-host", "stage-bar", "controls", "sidebar-toggle", "inspector-toggle"];
        let mut rt = window(crate::demo);
        for k in chrome {
            assert!(has(&rt, k), "{k} on screen before");
        }
        rt.key(cmd_alt('p'));
        settle(&mut rt);
        assert!(rt.state.presenting && ViewItem::Presentation.on(&rt.state));
        for k in chrome {
            assert!(!has(&rt, k), "{k} gone while presenting");
        }
        assert!(has(&rt, "device-screen"), "the device stays");
        rt.key(cmd_alt('p'));
        settle(&mut rt);
        assert!(!rt.state.presenting);
        for k in chrome {
            assert!(has(&rt, k), "{k} back after");
        }
    }

    /// The rail and the tabs layout's bar go too.
    #[test]
    fn the_rail_and_tabs_layouts_present_the_canvas_alone() {
        for layout in [crate::layouts::Layout::Rail, crate::layouts::Layout::Tabs] {
            let mut s = crate::init();
            s.layout = layout;
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let screen = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("device-screen")).expect("the device");
            let others = rt
                .elements()
                .into_iter()
                .filter(|e| {
                    e.role == "button" && e.rect[0] + e.rect[2] < screen.rect[0] - 1.0
                        || e.role == "button" && e.rect[0] > screen.rect[0] + screen.rect[2] + 1.0
                })
                .count();
            assert_eq!(others, 0, "{layout:?}: no button beside the device");
        }
    }

    /// Presenting is not saved with the panes: they are as chosen when it ends.
    #[test]
    fn the_panes_choices_survive_presenting() {
        let mut rt = window(crate::panes::panes_hidden_scene);
        rt.key(cmd_alt('p'));
        settle(&mut rt);
        rt.key(cmd_alt('p'));
        settle(&mut rt);
        assert!(!has(&rt, "device-list") && !has(&rt, "pane-host"), "both stay hidden as they were");
        assert!(!rt.state.prefs.current.sidebar.visible && !rt.state.prefs.current.inspector.visible);
    }

    /// A pane's shortcut while presenting leaves presentation and shows the pane; the HUD's
    /// doesn't leave.
    #[test]
    fn a_pane_shortcut_leaves_presentation_first() {
        let mut rt = window(scene);
        rt.key(cmd_alt('s'));
        settle(&mut rt);
        assert!(!rt.state.presenting && has(&rt, "device-list"), "the list is on screen");
        let mut rt = window(scene);
        rt.key(cmd_alt('f'));
        settle(&mut rt);
        assert!(rt.state.presenting && rt.state.prefs.current.frame_rate, "the HUD toggles in presentation");
    }

    /// The View menu's entry is checked while presenting; the screen takes the keyboard.
    #[test]
    fn the_menu_entry_is_checked_and_the_screen_takes_focus() {
        let mut rt = window(crate::demo);
        let entry = crate::panes::menu(&rt.state).into_iter().find(|e| e.id == "view-presentation").expect("the menu has it");
        assert!(!entry.checked);
        rt.update(move |s, tx| (entry.action)(s, tx));
        settle(&mut rt);
        let entry = crate::panes::menu(&rt.state).into_iter().find(|e| e.id == "view-presentation").expect("the menu has it");
        assert!(entry.checked, "checked while presenting");
        assert_eq!(
            rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
            Some("device-screen"),
            "typing goes to the device"
        );
    }

    /// Screenshot thumbnails aren't drawn while presenting.
    #[test]
    fn no_screenshot_thumbnails_while_presenting() {
        let (_, shots) = crate::shot_preview::SCENES.iter().find(|(n, _)| *n == "android-screenshot").expect("the scene");
        let previews =
            |rt: &Runtime<State>| rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("shot-preview-"))).count();
        let mut rt = window(*shots);
        assert!(previews(&rt) > 0, "drawn as a window");
        rt.state.presenting = true;
        settle(&mut rt);
        assert_eq!(previews(&rt), 0, "none while presenting");
    }

    /// Every form factor's scene presents the device's screen and no toolbar.
    #[test]
    fn every_scene_shows_the_screen_alone() {
        for (name, make) in SCENES {
            let rt = window(*make);
            assert!(has(&rt, "device-screen") || has(&rt, "device-pixels"), "{name}: the device");
            assert!(!has(&rt, "stage-bar") && !has(&rt, "device-list"), "{name}: no chrome");
        }
    }
}
