use rune::{Key, KeyEvent, Mods, Runtime};

use super::*;
use crate::registry::testing::{info, press, settle, window};
use crate::shortcut_label::as_host;

const HOSTS: [Host; 3] = [Host::Macos, Host::Windows, Host::Linux];

fn ev(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn cmd() -> Mods {
    Mods { cmd: true, ..Mods::default() }
}

fn cmd_with(shift: bool, alt: bool) -> Mods {
    Mods { cmd: true, shift, alt, ..Mods::default() }
}

fn send(rt: &mut Runtime<State>, k: KeyEvent) {
    rt.key(k);
    settle(rt);
}

fn label(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).unwrap_or_else(|| panic!("{key} is on screen")).label.unwrap_or_default()
}

/// Whether the element `key` is announced as disabled.
fn disabled(rt: &Runtime<State>, key: &str) -> bool {
    fn node(v: &rune::rune_json::Value, key: &str) -> Option<rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v.clone());
        }
        v["children"].as_array().into_iter().flatten().find_map(|c| node(c, key))
    }
    let n = node(&rt.accessibility_json(), key).unwrap_or_else(|| panic!("{key} in the accessibility tree"));
    n["states"].as_array().into_iter().flatten().any(|s| s == "disabled")
}

// ----- the keymap as data ----------------------------------------------------------------------

#[test]
fn the_defaults_have_no_conflict_on_any_host() {
    for h in HOSTS {
        assert_eq!(conflicts_on(h, &Keymap::new()), [], "{h:?}");
        for r in rows_on(h, &Keymap::new()) {
            assert!(!r.chords.is_empty(), "{h:?}: {} has a chord", r.id);
            for c in &r.chords {
                assert!(Chord::parse(c).is_ok(), "{h:?}: {} {c:?} parses", r.id);
            }
        }
    }
}

#[test]
fn a_conflicting_binding_is_refused_and_the_keymap_kept() {
    for h in HOSTS {
        let mut k = Keymap::new();
        let palette = sl::PALETTE.spelling_on(h);
        assert_eq!(
            bind(&mut k, h, "record", palette),
            Err(Refusal::Taken { by: "Command palette".into(), chord: canonical(palette) }),
            "{h:?}"
        );
        // Another rebindable's default, and the host's copy, are taken too.
        let down = sl::SPLIT_DOWN.spelling_on(h);
        assert!(matches!(bind(&mut k, h, "split-right", down), Err(Refusal::Taken { by, .. }) if by == "Split the pane down"), "{h:?}");
        assert!(matches!(bind(&mut k, h, "record", "mod+c"), Err(Refusal::Taken { by, .. }) if by == "Copy"), "{h:?}");
        assert!(k.is_empty(), "{h:?}: nothing was bound");
    }
    // "ctrl+b" is "mod+b" off macOS: the same keys, so the same conflict.
    let mut k = Keymap::new();
    assert!(bind(&mut k, Host::Windows, "record", "ctrl+shift+p").is_err());
    assert!(bind(&mut k, Host::Macos, "record", "ctrl+shift+p").is_ok(), "⌃⇧P isn't ⌘⇧P on macOS");
}

#[test]
fn a_hand_edited_conflict_is_found() {
    let mut k = Keymap::new();
    k.insert("split-right".into(), "Mod + Shift + D".into());
    let found = conflicts_on(Host::Macos, &k);
    assert_eq!(found.len(), 1, "{found:?}");
    let ids = [found[0].ids.0.as_str(), found[0].ids.1.as_str()];
    assert!(ids.contains(&"split-right") && ids.contains(&"split-down"), "{ids:?}");
    assert_eq!(found[0].chord, "mod+shift+d");
}

#[test]
fn a_key_that_types_and_an_unknown_action_are_refused() {
    let mut k = Keymap::new();
    assert_eq!(bind(&mut k, Host::Macos, "record", "shift+r"), Err(Refusal::Types("shift+r".into())));
    assert_eq!(bind(&mut k, Host::Macos, "record", "r"), Err(Refusal::Types("r".into())));
    assert!(matches!(bind(&mut k, Host::Macos, "record", "mod+nosuchkey"), Err(Refusal::Unreadable(_))));
    assert!(matches!(bind(&mut k, Host::Macos, "palette", "mod+alt+j"), Err(Refusal::Unknown(_))), "fixed shortcuts can't be rebound");
    assert_eq!(bind(&mut k, Host::Macos, "record", "f6"), Ok(()), "a function key alone is a command");
    assert_eq!(Refusal::Types("shift+r".into()).message_on(Host::Windows), "Shift+R types: add Ctrl or Alt");
}

/// Ctrl+Alt is AltGr on Windows, which types (ł, €): the editor refuses it there and says why;
/// the same chord is ⌘⌥ on macOS and binds. The host is data, so this runs on every build.
#[test]
fn ctrl_alt_is_refused_on_windows_only() {
    for spelling in ["mod+alt+e", "ctrl+alt+e", "mod+alt+shift+r"] {
        let mut k = Keymap::new();
        let canon = Chord::parse(spelling).expect("parses").to_string();
        assert_eq!(bind(&mut k, Host::Windows, "record", spelling), Err(Refusal::AltGr(canon.clone())), "{spelling}");
        assert!(k.is_empty(), "{spelling}: the keymap is kept");
        let why = Refusal::AltGr(canon).message_on(Host::Windows);
        assert!(why.contains("AltGr") && why.starts_with("Ctrl+Alt+"), "{why}");
    }
    let mut k = Keymap::new();
    assert_eq!(bind(&mut k, Host::Macos, "record", "mod+alt+e"), Ok(()), "⌘⌥E is free on macOS");
    let mut k = Keymap::new();
    assert_eq!(bind(&mut k, Host::Windows, "record", "alt+shift+e"), Ok(()), "Alt+Shift is not AltGr");
}

/// A hand-edited Ctrl+Alt chord is AltGr on Windows: not in force, reported, and the report says
/// what the editor's refusal says. macOS keeps it.
#[test]
fn a_hand_edited_altgr_chord_is_dropped_on_windows_only() {
    let mut k = Keymap::new();
    k.insert("record".into(), "ctrl+alt+r".into());
    let r = REBINDABLE.iter().find(|r| r.id == "record").expect("record");
    assert_eq!(chord_of(&k, r, Host::Windows), canonical(r.shortcut.spelling_on(Host::Windows)));
    let found = dropped_on(Host::Windows, &k);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].message().as_str()), ("record", "dropped: Ctrl+Alt is AltGr on Windows"));
    let refusal = Refusal::AltGr("ctrl+alt+r".into()).message_on(Host::Windows);
    assert!(refusal.contains(&found[0].why), "{refusal}");
    {
        let _h = as_host(Host::Windows);
        sync(&k);
        assert_eq!(bound(r.shortcut), None, "the default stays in force");
    }
    assert_eq!(chord_of(&k, r, Host::Macos), "ctrl+alt+r");
    assert_eq!(dropped_on(Host::Macos, &k), []);
    assert_eq!(dropped_on(Host::Linux, &k), []);
    {
        let _h = as_host(Host::Macos);
        sync(&Keymap::new());
        sync(&k);
        assert_eq!(bound(r.shortcut), Some("ctrl+alt+r"));
        sync(&Keymap::new());
    }
}

#[test]
fn the_editor_shows_a_dropped_altgr_chord() {
    let _h = as_host(Host::Windows);
    let mut rt = window(|s| {
        editor_scene(s);
        s.prefs.current.keymap.insert("record".into(), "ctrl+alt+r".into());
    });
    settle(&mut rt);
    assert_eq!(label(&rt, "shortcuts-dropped-0"), "dropped: Ctrl+Alt is AltGr on Windows");
}

/// Every shortcuts scene's rebinding is one Windows accepts.
#[test]
fn the_scenes_keymap_binds_on_every_host() {
    for (name, scene) in SCENES {
        let mut s = crate::init();
        scene(&mut s);
        for h in [Host::Macos, Host::Windows, Host::Linux] {
            for (id, chord) in &s.prefs.current.keymap {
                let mut k = Keymap::new();
                assert_eq!(bind(&mut k, h, id, chord), Ok(()), "{name}: {id} = {chord} on {h:?}");
            }
        }
    }
}

#[test]
fn binding_the_default_drops_the_rebinding() {
    let mut k = Keymap::new();
    bind(&mut k, Host::Macos, "record", "mod+alt+shift+r").expect("free");
    assert_eq!(k.get("record").map(String::as_str), Some("mod+alt+shift+r"));
    bind(&mut k, Host::Macos, "record", "mod+shift+r").expect("its own default");
    assert!(k.is_empty());
}

#[test]
fn a_rebinding_is_what_the_shortcut_matches_and_says() {
    let _h = as_host(Host::Macos);
    let mut k = Keymap::new();
    bind(&mut k, Host::Macos, "split-right", "mod+alt+e").expect("free");
    sync(&k);
    assert_eq!(sl::SPLIT_RIGHT.spelling(), "mod+alt+e");
    assert!(sl::SPLIT_RIGHT.matches(&ev(Key::Command('e'), cmd_with(false, true))));
    assert!(!sl::SPLIT_RIGHT.matches(&ev(Key::Command('d'), cmd())));
    assert_eq!(sl::SPLIT_RIGHT.label(), "⌘⌥E");
    assert_eq!(sl::SPLIT_DOWN.spelling(), "mod+shift+d", "the others keep their defaults");
    sync(&Keymap::new());
    assert_eq!(sl::SPLIT_RIGHT.spelling(), "mod+d");
}

#[test]
fn an_unreadable_rebinding_in_the_file_is_the_default() {
    let mut k = Keymap::new();
    k.insert("record".into(), "mod+".into());
    let row = rows_on(Host::Macos, &k).into_iter().find(|r| r.id == "record").expect("listed");
    assert_eq!(row.chords, ["mod+shift+r"]);
    sync(&k);
    assert_eq!(sl::RECORD.spelling(), "mod+shift+r");
    sync(&Keymap::new());
}

#[test]
fn a_key_press_is_spelled_for_the_host() {
    assert_eq!(spell(&ev(Key::Command('d'), cmd_with(true, true)), Host::Macos).as_deref(), Some("mod+alt+shift+d"));
    let ctrl_cmd = Mods { cmd: true, ctrl: true, ..Mods::default() };
    assert_eq!(spell(&ev(Key::Command('d'), ctrl_cmd), Host::Macos).as_deref(), Some("ctrl+mod+d"));
    assert_eq!(spell(&ev(Key::Command('d'), ctrl_cmd), Host::Windows).as_deref(), Some("mod+d"), "Ctrl is the primary key there");
    assert_eq!(spell(&ev(Key::Command(','), cmd()), Host::Macos).as_deref(), Some("mod+comma"));
    assert_eq!(spell(&ev(Key::Function(5), Mods::default()), Host::Linux).as_deref(), Some("f5"));
    assert_eq!(spell(&ev(Key::Left, Mods { alt: true, ..Mods::default() }), Host::Windows).as_deref(), Some("alt+left"));
    assert_eq!(spell(&ev(Key::Text("ab".into()), Mods::default()), Host::Macos), None);
    for (k, m) in [(Key::Command('d'), cmd_with(true, true)), (Key::Command(','), cmd()), (Key::Function(5), Mods::default())] {
        let s = spell(&ev(k.clone(), m), Host::Macos).expect("spelled");
        assert!(Chord::parse(&s).expect("parses").matches_on(&ev(k, m), rune::KeyPlatform::Mac), "{s} matches its own press");
    }
}

#[test]
fn the_sheet_is_drawn_for_the_host() {
    let mac = rows_on(Host::Macos, &Keymap::new());
    let palette = mac.iter().find(|r| r.id == "palette").expect("listed");
    assert_eq!(palette.labels_on(Host::Macos), ["⌘⇧P"]);
    for r in rows_on(Host::Windows, &Keymap::new()) {
        for l in r.labels_on(Host::Windows) {
            assert!(!l.contains(['⌘', '⌥', '⇧', '⌃']), "{}: {l}", r.id);
        }
    }
    assert!(rows_on(Host::Windows, &Keymap::new()).iter().any(|r| r.id == "close-window"), "Ctrl+W closes a pop-out on Windows");
    assert!(!rows_on(Host::Macos, &Keymap::new()).iter().any(|r| r.id == "close-window"));
    let groups: Vec<Group> = mac.iter().map(|r| r.group).collect();
    assert!(groups.is_sorted(), "the rows are in the sheet's order");
}

#[test]
fn the_help_menu_entry_is_data_on_every_host() {
    for h in HOSTS {
        let e = menu_on(h);
        assert_eq!((e.id, e.title.as_str(), e.menu), ("help-shortcuts", TITLE, Some("Help")));
        assert_eq!(e.shortcut, "mod+/");
        let _ = e.item();
    }
    assert_eq!(label_on(Host::Macos, &menu_on(Host::Macos).shortcut), "⌘/");
    assert_eq!(label_on(Host::Windows, &menu_on(Host::Windows).shortcut), "Ctrl+/");
    let _h = as_host(Host::Windows);
    let rt = window(crate::demo);
    let help = crate::menubar::menus(&rt.state).into_iter().find(|m| m.title == "Help").expect("a Help menu");
    assert!(
        help.rows.iter().any(|r| matches!(r, crate::menubar::Row::Line(l) if l.entry.id == "help-shortcuts")),
        "Windows' bar draws the entry"
    );
}

#[test]
fn the_keymap_round_trips_through_the_settings_file_and_an_older_file_has_none() {
    let old = crate::settings::parse(r#"{"version": 1, "last_device": "A"}"#).expect("an older file");
    assert!(old.keymap.is_empty());
    let mut s = crate::settings::Settings::default();
    assert!(!serde_json::to_string(&s).expect("json").contains("keymap"), "an empty keymap isn't written");
    s.keymap.insert("record".into(), "mod+alt+shift+r".into());
    let text = serde_json::to_string(&s).expect("json");
    assert_eq!(crate::settings::parse(&text).expect("parses"), s);
}

// ----- the window ------------------------------------------------------------------------------

#[test]
fn command_slash_opens_the_cheat_sheet_and_escape_closes_it() {
    let _h = as_host(Host::Macos);
    let mut rt = window(crate::demo);
    assert!(info(&rt, "shortcuts-frame").is_none());
    send(&mut rt, ev(Key::Command('/'), cmd()));
    assert!(info(&rt, "shortcuts-frame").is_some(), "⌘/ opens it");
    assert!(info(&rt, "shortcuts-page-sheet").is_some());
    for g in Group::ALL {
        assert!(info(&rt, &format!("shortcuts-group-{}", g.id())).is_some(), "{g:?}");
    }
    assert_eq!(label(&rt, "shortcuts-row-palette"), "Command palette: ⌘⇧P");
    assert_eq!(label(&rt, "shortcuts-row-split-right"), "Split the pane right: ⌘D");
    assert!(info(&rt, "shortcuts-row-host-mod-c").is_none(), "the host's own chords aren't listed");
    send(&mut rt, ev(Key::Escape, Mods::default()));
    assert!(info(&rt, "shortcuts-frame").is_none(), "Escape closes it");
    send(&mut rt, ev(Key::Command('/'), cmd()));
    send(&mut rt, ev(Key::Command('/'), cmd()));
    assert!(info(&rt, "shortcuts-frame").is_none(), "⌘/ again closes it");
}

#[test]
fn the_cheat_sheet_is_written_for_windows_there() {
    let _h = as_host(Host::Windows);
    let mut rt = window(scene);
    settle(&mut rt);
    assert_eq!(label(&rt, "shortcuts-row-palette"), "Command palette: Ctrl+Shift+P");
    assert_eq!(label(&rt, "shortcuts-row-record"), "Record or stop: Alt+Shift+R", "the scene's rebinding");
}

#[test]
fn the_editor_records_a_new_chord_that_takes_effect_and_resets() {
    let _h = as_host(Host::Macos);
    let mut rt = window(crate::demo);
    send(&mut rt, ev(Key::Command('/'), cmd()));
    press(&mut rt, "shortcuts-customize");
    assert!(info(&rt, "shortcuts-page-editor").is_some());
    for r in REBINDABLE {
        assert!(info(&rt, &format!("shortcuts-bind-{}", r.id)).is_some(), "{} is listed", r.id);
    }
    assert!(disabled(&rt, "shortcuts-reset-split-right"), "nothing to reset yet");
    press(&mut rt, "shortcuts-bind-split-right");
    assert_eq!(rt.state.shortcuts.recording, Some("split-right"));
    send(&mut rt, ev(Key::Command('e'), cmd_with(false, true)));
    assert_eq!(rt.state.shortcuts.recording, None);
    assert_eq!(rt.state.prefs.current.keymap.get("split-right").map(String::as_str), Some("mod+alt+e"));
    assert_eq!(label(&rt, "shortcuts-bind-split-right"), "Split the pane right: ⌘⌥E");
    assert!(sl::SPLIT_RIGHT.matches(&ev(Key::Command('e'), cmd_with(false, true))), "the window answers the new chord");
    // The recorded chord went to the editor only: the window didn't split.
    assert!(rt.state.actions.is_empty());
    press(&mut rt, "shortcuts-reset-split-right");
    assert!(rt.state.prefs.current.keymap.is_empty());
    assert_eq!(label(&rt, "shortcuts-bind-split-right"), "Split the pane right: ⌘D");
    assert!(sl::SPLIT_RIGHT.matches(&ev(Key::Command('d'), cmd())));
    press(&mut rt, "shortcuts-done");
    assert!(info(&rt, "shortcuts-page-sheet").is_some(), "Done goes back to the sheet");
}

#[test]
fn the_editor_refuses_a_chord_in_use_and_escape_cancels() {
    let _h = as_host(Host::Macos);
    let mut rt = window(editor_scene);
    press(&mut rt, "shortcuts-bind-split-right");
    send(&mut rt, ev(Key::Command('p'), cmd_with(true, false)));
    assert_eq!(rt.state.shortcuts.recording, Some("split-right"), "still recording");
    assert_eq!(label(&rt, "shortcuts-refused"), "⌘⇧P is already Command palette's");
    assert!(!rt.state.prefs.current.keymap.contains_key("split-right"));
    assert!(info(&rt, "shortcuts-frame").is_some(), "the palette didn't open over it");
    send(&mut rt, ev(Key::Escape, Mods::default()));
    assert_eq!(rt.state.shortcuts.recording, None, "Escape stops recording");
    assert!(info(&rt, "shortcuts-frame").is_some(), "and leaves the editor open");
    press(&mut rt, "shortcuts-reset-all");
    assert!(rt.state.prefs.current.keymap.is_empty(), "Reset All drops the scene's rebinding");
    send(&mut rt, ev(Key::Escape, Mods::default()));
    assert!(info(&rt, "shortcuts-frame").is_none());
}

#[test]
fn the_editor_shows_a_conflict_the_file_left() {
    let _h = as_host(Host::Macos);
    let mut rt = window(|s| {
        editor_scene(s);
        s.prefs.current.keymap.insert("split-right".into(), "mod+shift+d".into());
    });
    settle(&mut rt);
    assert_eq!(label(&rt, "shortcuts-conflict-0"), "Split the pane right and Split the pane down are both ⌘⇧D");
}

#[test]
fn every_shortcuts_scene_draws_its_page_with_unique_keys() {
    let _h = as_host(Host::Macos);
    for (name, make) in SCENES {
        let rt = window(make);
        assert!(info(&rt, "shortcuts-frame").is_some(), "{name}");
        let mut keys: Vec<String> =
            rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.key).filter(|k| k.starts_with("shortcuts-")).collect();
        keys.sort();
        let dupes: Vec<_> = keys.windows(2).filter(|w| w[0] == w[1]).map(|w| w[0].clone()).collect();
        assert!(dupes.is_empty(), "{name}: keys used twice: {dupes:?}");
    }
    let rt = window(refused_scene);
    assert_eq!(label(&rt, "shortcuts-refused"), "⌘⇧P is already Command palette's");
}
