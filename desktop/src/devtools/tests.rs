use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rune::{Env, Runtime, Tx};
use sim_core::devtools::{Dock, Level, Ring};

use super::*;
use crate::{Action, view};

/// The ring and the open flag are the process's: a test that touches them takes the turn.
fn serial() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// A made-up token: never a real credential.
fn fake_token() -> String {
    format!("ghp_{}", "a1B2".repeat(8))
}

fn runtime(scene: fn(&mut State)) -> Runtime<State> {
    let mut s = crate::init();
    scene(&mut s);
    let mut rt = Runtime::new(s, view::view, (1340.0, 900.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

fn press(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn texts(rt: &Runtime<State>) -> String {
    rt.elements().iter().flat_map(|e| [e.label.clone(), e.help.clone(), e.text.clone()]).flatten().collect::<Vec<_>>().join("\n")
}

#[test]
fn devtools_the_ring_is_bounded_and_keeps_what_came_before_the_host_opened() {
    let _turn = serial();
    *ring() = Ring::new(4);
    for i in 0..6 {
        record_at(Level::Info, "t", &format!("before the host: {i}"));
    }
    let (len, dropped) = {
        let r = ring();
        (r.len(), r.dropped())
    };
    assert_eq!((len, dropped), (4, 2));
    let rt = runtime(|s| {
        s.devtools.open = true;
        OPEN.store(true, Ordering::Relaxed);
    });
    let shown = texts(&rt);
    assert!(shown.contains("before the host: 5") && shown.contains("before the host: 2"), "{shown}");
    assert!(!shown.contains("before the host: 1"), "dropped events are gone");
    *ring() = Ring::default();
    OPEN.store(false, Ordering::Relaxed);
}

#[test]
fn devtools_filters_and_commands_change_the_view() {
    let _turn = serial();
    *ring() = demo_ring();
    let mut s = crate::init();
    let r = ring().clone();
    let ui = &mut s.devtools.console;
    assert_eq!(ui.console.visible(&r).len(), 8);
    console::apply(ui, "level warn", &r);
    assert_eq!(ui.console.visible(&r).len(), 2);
    assert_eq!(ui.reply, Some(("showing warn and worse".into(), false)));
    console::apply(ui, "find doctor", &r);
    assert_eq!((ui.console.visible(&r).len(), ui.find.text.as_str()), (1, "doctor"), "the find box follows the command");
    console::apply(ui, "rm -rf /", &r);
    assert!(ui.reply.as_ref().is_some_and(|(m, failed)| *failed && m.contains("unknown command")), "{:?}", ui.reply);
    console::apply(ui, "reset", &r);
    assert_eq!(ui.console.visible(&r).len(), 8);
    let copy = console::apply(ui, "export", &r).expect("export gives its text");
    assert_eq!(copy.lines().count(), 8);
    *ring() = Ring::default();
}

#[test]
fn devtools_the_chips_and_boxes_drive_the_filter() {
    let _turn = serial();
    let mut rt = runtime(scene_bottom_for_test);
    assert_eq!(rt.state.devtools.console.console.visible(&ring()).len(), 8);
    press(&mut rt, "devtools-level-trace");
    press(&mut rt, "devtools-level-debug");
    press(&mut rt, "devtools-level-info");
    assert_eq!(rt.state.devtools.console.console.visible(&ring()).len(), 2, "warn and error remain");
    // Rows that left slide out over some frames.
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let seen = texts(&rt);
    assert!(seen.contains("doctor is slow") && !seen.contains("scanned 4 devices"), "{seen}");
    press(&mut rt, "devtools-pause");
    assert!(rt.state.devtools.console.console.is_paused());
    press(&mut rt, "devtools-clear");
    assert_eq!(rt.state.devtools.console.console.visible(&ring()).len(), 0);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    assert!(texts(&rt).contains("Nothing matches"));
    *ring() = Ring::default();
}

fn scene_bottom_for_test(s: &mut State) {
    scene_bottom(s);
}

#[test]
fn devtools_a_token_shaped_string_never_appears_in_a_view_snapshot_or_export() {
    let _turn = serial();
    *ring() = Ring::default();
    let token = fake_token();
    record_at(Level::Error, "simee_desktop::share", &format!("sign in failed with {token} and password=hunter2"));
    ring().push(0, Level::Info, "t", "a field", &[("api_key", &token), ("note", &format!("x {token}"))]);
    let rt = runtime(scene_open_keeping_ring);
    let r = ring().clone();
    let mut ui = console::Ui::default();
    let export = console::apply(&mut ui, "export", &r).expect("export");
    let published = {
        let dir = std::env::temp_dir().join(format!("simee-devtools-desktop-{}", std::process::id()));
        publisher::write_now(&dir).expect("publish");
        let text = std::fs::read_to_string(dir.join(sim_core::devtools_store::FILE)).expect("file");
        let _ = std::fs::remove_dir_all(&dir);
        text
    };
    for (what, text) in [
        ("view", texts(&rt)),
        ("accessibility tree", format!("{:?}", rt.accessibility_tree())),
        ("snapshot", snapshot_of(&rt.state)),
        ("export", export),
        ("published file", published),
    ] {
        assert!(!text.contains(&token) && !text.contains("hunter2"), "{what} leaks a secret: {text}");
    }
    assert!(snapshot_of(&rt.state).contains(sim_core::redact::REDACTED));
    *ring() = Ring::default();
}

fn scene_open_keeping_ring(s: &mut State) {
    s.devtools.open = true;
}

fn snapshot_of(s: &State) -> String {
    snapshots(s).iter().map(|(_, v)| v.to_string()).collect()
}

#[test]
fn devtools_closed_it_asks_for_no_frame_and_no_wake() {
    let _turn = serial();
    let woken = Arc::new(AtomicUsize::new(0));
    let w = woken.clone();
    *lock(&WAKER) = Some(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));
    OPEN.store(false, Ordering::Relaxed);
    let mut rt = runtime(|_| {});
    rt.poll = Some(crate::poll);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None, "a still window sleeps");
    let mut tx = Tx::default();
    for i in 0..50 {
        record_at(Level::Info, "t", &format!("event {i}"));
        assert!(!poll(&mut rt.state, &mut tx), "closed: a new event is no reason for a frame");
    }
    assert_eq!(woken.load(Ordering::Relaxed), 0, "closed: an event wakes nothing");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None, "closed: no wake is scheduled");
    assert!(rt.find("devtools").is_none(), "closed: nothing of the host is drawn");
    // Open, the same events wake the window and ask for a frame.
    toggle(&mut rt.state);
    record_at(Level::Info, "t", "while open");
    assert!(woken.load(Ordering::Relaxed) > 0, "open: an event wakes the window");
    assert!(poll(&mut rt.state, &mut tx), "open: a new event is a frame");
    assert!(!poll(&mut rt.state, &mut tx), "open: and only the first poll after it");
    toggle(&mut rt.state);
    *lock(&WAKER) = None;
    *ring() = Ring::default();
}

#[test]
fn devtools_the_chord_opens_and_closes_it_and_the_choices_persist() {
    let _turn = serial();
    let mut rt = runtime(|_| {});
    rt.on_key = Some(crate::on_key);
    let chord = rune::KeyEvent {
        key: rune::Key::Command('j'),
        mods: if crate::shortcut_label::host() == crate::host_terms::Host::Windows {
            rune::Mods { ctrl: true, shift: true, ..rune::Mods::default() }
        } else {
            rune::Mods { cmd: true, alt: true, ctrl: cfg!(not(target_os = "macos")), ..rune::Mods::default() }
        },
    };
    assert!(CHORD.matches(&chord), "the test's chord is the host's");
    rt.key(chord.clone());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.devtools.open && rt.find("devtools").is_some());
    press(&mut rt, "devtools-dock-right");
    press(&mut rt, "devtools-larger");
    let p = &rt.state.prefs.current.devtools;
    assert_eq!((p.dock, p.size), (Dock::Right, 460.0), "the dock side and size are settings");
    assert_eq!(rt.state.prefs.current.devtools.panel, "", "an unset panel is the first");
    press(&mut rt, "devtools-tab-console");
    assert_eq!(rt.state.prefs.current.devtools.panel, "console");
    let json = serde_json::to_string(&rt.state.prefs.current).expect("settings serialize");
    let back: crate::settings::Settings = serde_json::from_str(&json).expect("settings read back");
    assert_eq!(back.devtools, rt.state.prefs.current.devtools);
    assert!(
        !serde_json::to_string(&crate::settings::Settings::default()).expect("serialize").contains("devtools"),
        "the default leaves no key"
    );
    press(&mut rt, "devtools-close");
    assert!(!rt.state.devtools.open && rt.find("devtools").is_none());
    OPEN.store(false, Ordering::Relaxed);
}

#[test]
fn devtools_a_size_is_kept_inside_what_a_window_can_take() {
    let mut s = crate::init();
    s.prefs.current.devtools.size = 99_999.0;
    assert_eq!(size(&s), 700.0);
    s.prefs.current.devtools.dock = Dock::Left;
    assert_eq!(size(&s), 900.0);
    s.prefs.current.devtools.size = f32::NAN;
    assert_eq!(size(&s), 420.0);
}

#[test]
fn devtools_the_registry_names_the_same_panels_as_the_model_and_each_has_a_snapshot() {
    let _turn = serial();
    assert_eq!(PANELS.iter().map(|p| p.info.id).collect::<Vec<_>>(), sim_core::devtools::PANELS.iter().map(|p| p.id).collect::<Vec<_>>());
    let s = crate::init();
    for (id, snap) in snapshots(&s) {
        assert_eq!(snap["panel"], id);
        assert_eq!(snap["version"], 1);
    }
    let mut s = crate::init();
    s.prefs.current.devtools.panel = "nonsense".into();
    assert_eq!(selected(&s).info.id, "console", "a panel that isn't registered falls back to the first");
}

#[test]
fn devtools_scenes_show_the_host_docked_on_each_side() {
    let _turn = serial();
    for (name, scene) in SCENES {
        let rt = runtime(*scene);
        let open = *name != "devtools-closed";
        assert_eq!(rt.find("devtools").is_some(), open, "{name}");
        if open {
            let host = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("devtools")).expect("host").rect;
            let window = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("devtools-dock")).expect("dock").rect;
            let [hx, hy, hw, hh] = host;
            let [wx, wy, ww, wh] = window;
            match *name {
                "devtools-right" => assert!(hx + hw >= wx + ww - 1.0 && hh >= wh - 1.0, "{name}: {host:?} in {window:?}"),
                _ => assert!(hy + hh >= wy + wh - 1.0 && hw >= ww - 1.0, "{name}: {host:?} in {window:?}"),
            }
        }
    }
    *ring() = Ring::default();
}

/// Writes the scenes as PNGs for a pull request's captures: `SIMEE_DEVTOOLS_PNG=<dir>`.
#[test]
fn devtools_scenes_can_be_written_as_pictures() {
    let Some(dir) = std::env::var_os("SIMEE_DEVTOOLS_PNG") else { return };
    let _turn = serial();
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).expect("dir");
    for (name, scene) in SCENES {
        let rt = runtime(*scene);
        let size = (2680u32, 1800u32);
        let scene = rune::render::cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, rt.clear_color())
            .spatial_nodes(rt.spatial_nodes());
        let mut px = vec![0u8; size.0 as usize * size.1 as usize * 4];
        rune::render::cpu_boot::paint(&scene, &mut rune::render::cpu_boot::Target::new(&mut px, size.0, size.1), 1).expect("paint");
        let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("file");
        let mut enc = png::Encoder::new(file, size.0, size.1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().expect("header").write_image_data(&px).expect("data");
    }
}

// ----- State and Actions (#3849) ----------------------------------------------------------------

/// A runtime whose `poll` runs, so queued actions run.
fn polled(scene: fn(&mut State)) -> Runtime<State> {
    let mut rt = runtime(scene);
    rt.poll = Some(crate::poll);
    rt
}

/// Frames until the window's own queued actions (a pane that loads) have run.
fn settle(rt: &mut Runtime<State>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    fresh_actions();
}

fn fresh_actions() {
    *actions::log() = sim_core::devtools_actions::ActionLog::default();
}

fn opened(s: &mut State) {
    crate::demo(s);
    s.devtools.open = true;
    s.prefs.current.devtools.panel = "actions".into();
    OPEN.store(true, Ordering::Relaxed);
}

fn names() -> Vec<(String, Option<bool>)> {
    actions::log().iter().map(|e| (e.name.clone(), e.changed)).collect()
}

#[test]
fn devtools_actions_are_recorded_with_a_duration_and_whether_they_changed_anything_visible() {
    let _turn = serial();
    fresh_actions();
    let mut rt = polled(opened);
    settle(&mut rt);
    rt.state.selected = Some("A1".into());
    rt.state.actions.push(Action::Select("B2".into()));
    rt.frame(1.0 / 60.0);
    rt.state.actions.push(Action::Select("B2".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(names(), [("Select".to_owned(), Some(true)), ("Select".to_owned(), Some(false))], "the repeat changed nothing visible");
    let log = actions::log();
    let last = log.iter().last().expect("an entry");
    assert!(last.summary.contains("B2") && last.at_ms > 0, "{last:?}");
    let v = log.snapshot(10);
    assert_eq!((v["measured"].as_u64(), v["unchanged"].as_u64()), (Some(2), Some(1)));
    drop(log);
    OPEN.store(false, Ordering::Relaxed);
    fresh_actions();
}

#[test]
fn devtools_a_closed_host_still_rings_the_action_but_measures_no_change() {
    let _turn = serial();
    fresh_actions();
    OPEN.store(false, Ordering::Relaxed);
    let mut rt = polled(crate::demo);
    settle(&mut rt);
    rt.state.actions.push(Action::Select("B2".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(names(), [("Select".to_owned(), None)]);
    fresh_actions();
}

#[test]
fn devtools_pause_holds_queued_actions_and_step_runs_exactly_one() {
    let _turn = serial();
    fresh_actions();
    let mut rt = polled(opened);
    settle(&mut rt);
    press(&mut rt, "devtools-actions-pause");
    assert!(rt.state.devtools.actions.gate.is_paused());
    rt.state.selected = Some("A1".into());
    rt.state.actions.push(Action::Select("B2".into()));
    rt.state.actions.push(Action::Select("C3".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected.as_deref(), Some("A1"), "nothing ran while paused");
    assert_eq!(rt.state.devtools.actions.gate.held_len(), 2);
    assert!(names().is_empty());
    assert_eq!(actions::log().held().len(), 2, "the API's copy says what is held");
    press(&mut rt, "devtools-actions-step");
    assert_eq!(rt.state.selected.as_deref(), Some("B2"), "Step ran the oldest");
    assert_eq!(rt.state.devtools.actions.gate.held_len(), 1);
    assert_eq!(names().len(), 1);
    assert!(actions::log().iter().next().is_some_and(|e| e.stepped));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected.as_deref(), Some("B2"), "and only one");
    press(&mut rt, "devtools-actions-pause");
    assert_eq!(rt.state.selected.as_deref(), Some("C3"), "Resume ran the rest");
    assert_eq!(actions::log().held().len(), 0);
    OPEN.store(false, Ordering::Relaxed);
    fresh_actions();
}

#[test]
fn devtools_closing_the_host_runs_what_a_pause_held() {
    let _turn = serial();
    fresh_actions();
    let mut rt = polled(opened);
    settle(&mut rt);
    press(&mut rt, "devtools-actions-pause");
    rt.state.actions.push(Action::Select("B2".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.devtools.actions.gate.held_len(), 1);
    rt.update(|s, _| toggle(s));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected.as_deref(), Some("B2"));
    assert!(!rt.state.devtools.actions.gate.is_paused());
    fresh_actions();
}

#[test]
fn devtools_the_actions_ring_and_the_state_tree_reach_the_api_and_hold_no_secret() {
    let _turn = serial();
    fresh_actions();
    let token = fake_token();
    let mut rt = polled(opened);
    settle(&mut rt);
    rt.state.status = Some(format!("failed with {token}"));
    rt.state.actions.push(Action::Select(format!("udid-{token}")));
    rt.frame(1.0 / 60.0);
    let dir = std::env::temp_dir().join(format!("simee-devtools-actions-{}", std::process::id()));
    publisher::write_now(&dir).expect("publish");
    let host = sim_core::devtools_store::read(&dir, now_ms()).expect("read");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(host.panels["actions"]["actions"][0]["name"], "Select");
    assert!(host.panels["state"]["tree"]["selection"]["devices"].is_number());
    // The status line of the window itself shows what it shows; the host must not.
    rt.update(|s, _| s.prefs.current.devtools.panel = "state".into());
    rt.frame(1.0 / 60.0);
    let host_view: String = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("devtools-state")))
        .flat_map(|e| [e.label.clone(), e.text.clone()])
        .flatten()
        .collect();
    assert!(host_view.contains("selection"), "the State panel is on screen: {host_view}");
    let all = format!("{:?}{host_view}", host.panels);
    assert!(!all.contains(&token), "a secret reached the ring, the tree or the view: {all}");
    OPEN.store(false, Ordering::Relaxed);
    *state::PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    fresh_actions();
}

#[test]
fn devtools_the_state_panel_lists_the_tree_and_folds_a_node() {
    let _turn = serial();
    let mut rt = polled(|s| {
        opened(s);
        s.prefs.current.devtools.panel = "state".into();
    });
    assert!(rt.find("devtools-state-tree").is_some());
    let shown = texts(&rt);
    assert!(shown.contains("selection") && shown.contains("settings"), "{shown}");
    let before = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("devtools-state-") && k != "devtools-state-tree"))
        .count();
    press(&mut rt, "devtools-state-fold");
    let after = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("devtools-state-") && k != "devtools-state-tree"))
        .count();
    assert!(after < before, "{after} < {before}");
    press(&mut rt, "devtools-state-unfold");
    assert!(rt.state.devtools.state.folded.is_empty());
    OPEN.store(false, Ordering::Relaxed);
}

// ----- Elements (#3850) -------------------------------------------------------------------------

fn elements_open(s: &mut State) {
    crate::demo(s);
    s.devtools.open = true;
    s.prefs.current.devtools.panel = "elements".into();
    OPEN.store(true, Ordering::Relaxed);
}

fn close_elements(rt: &mut Runtime<State>) {
    OPEN.store(false, Ordering::Relaxed);
    elements::release(&mut rt.state);
}

#[test]
fn devtools_the_elements_tree_is_the_window_without_the_host() {
    let _turn = serial();
    let mut rt = polled(elements_open);
    settle(&mut rt);
    let tree = &rt.state.devtools.elements.tree;
    assert!(tree.nodes.len() > 20, "the window's elements are read: {}", tree.nodes.len());
    let keys: Vec<&str> = tree.nodes.iter().filter_map(|n| n.key.as_deref()).collect();
    assert!(!keys.iter().any(|k| k.starts_with("devtools")), "the host is left out: {keys:?}");
    assert!(tree.nodes.iter().all(|n| n.parent.is_none_or(|p| p < n.index)), "a parent comes before its children");
    assert!(tree.nodes.iter().any(|n| n.fill.as_ref().is_some_and(|f| f.token.is_some())), "a fill in the theme names its token");
    close_elements(&mut rt);
}

#[test]
fn devtools_inspect_selects_the_element_under_the_pointer_and_the_panel_shows_its_box_and_styles() {
    let _turn = serial();
    let mut rt = polled(elements_open);
    settle(&mut rt);
    press(&mut rt, "devtools-elements-inspect");
    assert!(rt.state.devtools.elements.inspect);
    let target = {
        let ui = &rt.state.devtools.elements;
        ui.tree
            .nodes
            .iter()
            .find(|n| n.key.is_some() && n.rect[2] > 20.0 && n.rect[3] > 12.0 && n.fill.is_some())
            .cloned()
            .expect("a keyed element")
    };
    let (x, y) = (target.visible[0] + target.visible[2] / 2.0, target.visible[1] + target.visible[3] / 2.0);
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    let hovered = rt.state.devtools.elements.hover.clone().expect("the element under the pointer is outlined");
    assert!(rt.find("devtools-inspect-hover").is_some(), "the outline is drawn");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let ui = &rt.state.devtools.elements;
    assert_eq!(ui.selected.as_deref(), Some(hovered.as_str()), "a press selects what was outlined");
    assert!(!ui.inspect, "and ends inspect");
    let snap = elements::snapshot(&rt.state);
    assert_eq!(snap["selected"]["path"], hovered.as_str());
    assert!(snap["selected"]["box"]["rect"].is_array() && snap["selected"]["styles"]["radius"].is_object());
    let shown = texts(&rt);
    assert!(shown.contains("padding + border") && shown.contains("layer"), "the details are drawn: {shown}");
    close_elements(&mut rt);
}

#[test]
fn devtools_the_tree_holds_none_of_the_host_and_search_narrows_it() {
    let _turn = serial();
    let mut rt = polled(elements_open);
    settle(&mut rt);
    let panel = rt.find("devtools-elements-bar").expect("the host is on screen");
    press(&mut rt, "devtools-elements-inspect");
    let before = rt.state.devtools.elements.selected.clone();
    rt.pointer_move(panel.0, panel.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.devtools.elements.hover, None, "the host is not outlined");
    rt.pointer_down(panel.0, panel.1);
    rt.pointer_up(panel.0, panel.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.devtools.elements.selected, before, "a press on the host selects nothing");
    let tree = &rt.state.devtools.elements.tree;
    assert!(
        tree.nodes.iter().all(|n| n.key.as_deref().is_none_or(|k| !k.starts_with("devtools"))),
        "the host's own elements are not in the tree"
    );
    let all = rt.state.devtools.elements.tree.nodes.len();
    let found = rt.state.devtools.elements.tree.search("sidebar").len();
    assert!(found > 0 && found < all, "{found} of {all}");
    close_elements(&mut rt);
}

#[test]
fn devtools_the_elements_snapshot_reaches_the_api_while_the_panel_shows_and_leaves_with_it() {
    let _turn = serial();
    let mut rt = polled(elements_open);
    settle(&mut rt);
    let path = rt.state.devtools.elements.tree.nodes[3].path.clone();
    rt.update(|s, _| elements::select_for_test(s, &path));
    rt.frame(1.0 / 60.0);
    let dir = std::env::temp_dir().join(format!("simee-devtools-elements-{}", std::process::id()));
    publisher::write_now(&dir).expect("publish");
    let host = sim_core::devtools_store::read(&dir, now_ms()).expect("read");
    assert_eq!(host.panels["elements"]["selected"]["path"], path.as_str());
    assert!(host.panels["elements"]["nodes"].as_array().is_some_and(|n| n.len() > 20));
    // Another panel: the tree is let go and no longer published.
    rt.update(|s, _| s.prefs.current.devtools.panel = "console".into());
    rt.frame(1.0 / 60.0);
    publisher::write_now(&dir).expect("publish");
    let host = sim_core::devtools_store::read(&dir, now_ms()).expect("read");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!host.panels.contains_key("elements"));
    assert!(rt.state.devtools.elements.tree.nodes.is_empty());
    close_elements(&mut rt);
}

#[test]
fn devtools_the_elements_theme_tokens_match_runes() {
    use rune::tok::{radius, type_};
    for (name, v) in sim_core::devtools_elements::RADII {
        let rune_v = match *name {
            "radius::SM" => radius::SM,
            "radius::MD" => radius::MD,
            "radius::LG" => radius::LG,
            other => unreachable!("no such radius token {other}"),
        };
        assert_eq!(*v, rune_v, "{name}");
    }
    for (name, size, weight) in sim_core::devtools_elements::TYPES {
        let st = match *name {
            "type_::BODY" => type_::BODY,
            "type_::LABEL" => type_::LABEL,
            "type_::SECTION" => type_::SECTION,
            "type_::TITLE" => type_::TITLE,
            "type_::MONO_CAPTION" => type_::MONO_CAPTION,
            other => unreachable!("no such type token {other}"),
        };
        assert_eq!((*size, *weight), (st.size, st.weight), "{name}");
    }
}
