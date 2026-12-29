//! The right sidebar (#662): the pane table, the tab bar's plan and animation, each pane on both
//! platforms, the canvas holding only the device, persistence and migration, and the keys.

use super::*;
use crate::settings::{Settings, Store};
use rune::{Env, Key, Mods, Runtime};

fn runtime(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
    let mut s = crate::init();
    scene(&mut s);
    let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..12 {
        rt.frame(1.0 / 12.0);
    }
}

fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn press(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn cmd_alt(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } }
}

fn within(outer: [f32; 4], inner: [f32; 4]) -> bool {
    inner[0] >= outer[0] - 0.5
        && inner[1] >= outer[1] - 0.5
        && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
        && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

// ----- the table and the plan -------------------------------------------------------------------

/// The registry seam: one row per pane, in the order the tab bar shows, each with its own id, a
/// digit chord by its place, and Logs and Network keeping ⌘⌥L and ⌘⌥N. Resources is the left
/// pane's (#701), not a pane.
#[test]
fn the_pane_table_is_in_order_and_complete() {
    assert_eq!(PANES.len(), PaneId::ALL.len());
    for (i, (row, pane)) in PANES.iter().zip(PaneId::ALL).enumerate() {
        assert_eq!(row.pane, pane, "row {i}");
        assert_eq!(PaneId::named(row.id), Some(pane));
        assert_eq!(pane.digit(), char::from_digit(i as u32 + 1, 10));
    }
    let names: Vec<&str> = PaneId::ALL.map(PaneId::name).to_vec();
    assert_eq!(
        names,
        [
            "Tools",
            "Logs",
            "Network",
            "Storage",
            "Processes",
            "Preferences",
            "Database",
            "Certificates",
            "Memory",
            "Camera",
            "Tooling",
            "Recordings",
            "Performance",
            "Camera sources",
            "Events",
            "Storyboard",
            "Health",
            "Failures",
            "Navigation",
            "Accessibility"
        ]
    );
    assert_eq!(PaneId::Logs.help(), "Logs (⌘⌥2, ⌘⌥L)");
    assert_eq!(PaneId::Network.shortcuts(), "⌘⌥3, ⌘⌥N");
    assert_eq!(PaneId::named("resources"), None, "Resources isn't a pane (#701)");
    // A pop-out hosts the panes it can load for its own device.
    let hosted: Vec<PaneId> = PANES.iter().filter(|p| p.popout.is_some()).map(|p| p.pane).collect();
    assert_eq!(hosted, [PaneId::Logs, PaneId::Network, PaneId::Storage, PaneId::Processes, PaneId::Camera]);
}

/// Wide: every tab named. Narrower: only the selected one. Narrower still: as many as fit beside
/// the … button, the selected one always on the bar (in its place in the order), the rest in the
/// menu, in order.
#[test]
fn the_tab_bar_plans_names_then_icons_then_overflow() {
    // The tabs are the device's panes: host panes are pages of the left pane (#1349, #1372).
    let all = crate::placement::offered(&crate::init());
    let wide = plan(&all, PaneId::Logs, Some(2000.0));
    assert!(wide.more.is_empty() && wide.tabs.iter().all(|p| p.named), "{wide:?}");
    let default = plan(&all, PaneId::Network, Some(INSPECTOR_W));
    // The default width holds every tab up to Performance; the Accessibility pane (#671), the
    // fourteenth device pane, sends the last three into the … menu.
    assert_eq!(default.more, [PaneId::Events, PaneId::Storyboard, PaneId::Accessibility], "{default:?}");
    assert_eq!(
        default.tabs.iter().filter(|p| p.named).map(|p| p.pane).collect::<Vec<_>>(),
        [PaneId::Network],
        "only the selected tab's name"
    );
    let narrow = plan(&all, PaneId::Memory, Some(256.0));
    assert!(!narrow.more.is_empty(), "{narrow:?}");
    let on_bar: Vec<PaneId> = narrow.tabs.iter().map(|p| p.pane).collect();
    assert!(on_bar.contains(&PaneId::Memory), "the selected tab stays on the bar: {on_bar:?}");
    assert_eq!(on_bar.last(), Some(&PaneId::Memory), "in its place in the order");
    let mut every: Vec<PaneId> = on_bar.iter().chain(&narrow.more).copied().collect();
    every.sort();
    assert_eq!(every, all, "every pane is on the bar or in the menu, once");
    let end = narrow.tabs.last().map(|p| p.x + p.w).unwrap_or(0.0);
    assert!(end + TAB_GAP + MORE_W <= 256.0 + 0.5, "the tabs leave the … button its room: {end}");
    // Tabs sit side by side, the indicator at the selected one.
    for pair in narrow.tabs.windows(2) {
        assert!((pair[0].x + pair[0].w + TAB_GAP - pair[1].x).abs() < 0.01);
    }
    let (x, w) = narrow.indicator(PaneId::Memory).expect("the indicator");
    let memory = narrow.tabs.iter().find(|p| p.pane == PaneId::Memory).expect("Memory");
    assert_eq!((x, w), (memory.x, memory.w));
    assert_eq!(plan(&all, PaneId::Tools, None), plan(&all, PaneId::Tools, Some(INSPECTOR_W)), "unlaid: the default width");
}

const INSPECTOR_W: f32 = crate::panes::INSPECTOR_DEFAULT - 2.0 * PAD;

// ----- the window -------------------------------------------------------------------------------

/// A tab press selects its pane; the indicator is one element that slides from the old tab to the
/// new: a frame in, it is on its way (between them), and it comes to rest on the new tab.
#[test]
fn a_tab_selects_its_pane_and_the_indicator_slides_there() {
    let mut rt = runtime(crate::demo, (1340.0, 870.0));
    assert_eq!(selected(&rt.state), PaneId::Tools);
    let from = info(&rt, "sidebar-tab-indicator").expect("the indicator").rect;
    let tools = info(&rt, "sidebar-tab-tools").expect("Tools' tab").rect;
    assert!((from[0] - tools[0]).abs() < 0.5 && (from[2] - tools[2]).abs() < 0.5, "under the selected tab: {from:?} {tools:?}");
    let (x, y) = rt.find("sidebar-tab-processes").expect("Processes' tab");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(selected(&rt.state), PaneId::Processes);
    let moving = info(&rt, "sidebar-tab-indicator").expect("the indicator");
    assert!(
        moving.rect[0] > from[0] + 0.5 && moving.rect[0] < moving.target[0] - 0.5,
        "mid-slide: {:?} toward {:?}",
        moving.rect,
        moving.target
    );
    settle(&mut rt);
    let rest = info(&rt, "sidebar-tab-indicator").expect("the indicator");
    let processes = info(&rt, "sidebar-tab-processes").expect("Processes' tab").rect;
    assert_eq!(rest.rect, rest.target, "at rest");
    assert!((rest.rect[0] - processes[0]).abs() < 0.5 && (rest.rect[2] - processes[2]).abs() < 0.5, "{:?} {processes:?}", rest.rect);
    assert!(info(&rt, "panel-processes").is_some(), "the pane fills the sidebar");
}

/// What each pane shows from fakes, on iOS and on Android, in the sidebar: a pane whose data a
/// platform can't supply yet still shows, with its empty state and the issue for it.
#[test]
fn every_pane_builds_on_both_platforms() {
    let expect = |pane: PaneId, android: bool| -> &'static [&'static str] {
        match (pane, android) {
            (PaneId::Tools, false) => &["ios-tools", "tools-pane", "overlay-blended-layers"],
            (PaneId::Tools, true) => &["android-tools-pane", "tools-pane", "log-0"],
            (PaneId::Logs, false) => &["pane-log-0", "logs-2m"],
            (PaneId::Logs, true) => &["pane-log-0"],
            (PaneId::Network, _) => &["panel-network", "net-lte", "net-traffic", "requests-table", "request-detail"],
            (PaneId::Storage, _) => &["panel-storage", "container-0"],
            (PaneId::Processes, _) => &["panel-processes", "process-0"],
            (PaneId::Preferences, _) => &["panel-preferences", "prefs-live", "prefs-apps", "prefs-stores", "prefs-recent-0"],
            (PaneId::Database, _) => &["panel-database", "db-apps", "db-files", "db-table-orders", "db-cell-0-1", "db-live"],
            (PaneId::Certificates, false) => &["panel-certificates", "certs-inspection", "certs-install", "cert-0-remove", "certs-system"],
            (PaneId::Certificates, true) => {
                &["panel-certificates", "certs-scope-system", "certs-scope-user", "cert-0-remove", "certs-note-0"]
            }
            (PaneId::Memory, _) => &["panel-memory", "mem-result", "mem-heap-0", "mem-artifact-0"],
            (PaneId::Camera, _) => &["panel-camera", "camera-link-back", "camera-sources", "camera-thumb:pattern:testcard"],
            (PaneId::Tooling, _) => &["panel-tooling", "tooling-inventory", "tooling-updates", "tooling-cleanup", "tooling-cand-0"],
            (PaneId::Recordings, _) => {
                &["panel-recordings", "recordings-total", "recording-20261201-110000", "recording-20261128-090000-delete"]
            }
            (PaneId::Performance, _) => &["panel-performance", "perf-verdict", "perf-plot:frames.fps", "perf-breach:frames.fps:0"],
            (PaneId::CameraSources, _) => {
                &["panel-camera-sources", "camera-sources", "camera-thumb:pattern:testcard", "camera-used:pattern:testcard"]
            }
            // No recording plays in these scenes: the pane lists the device's SDK events.
            (PaneId::Events, _) => &["panel-events", "sdk-search", "sdk-kind-crash"],
            (PaneId::Storyboard, _) => &["panel-storyboard", "storyboard-path", "storyboard-play", "storyboard-step"],
            (PaneId::Failures, _) => &["panel-failures", "failures-row-0", "failures-row-1", "failures-hint"],
            (PaneId::Health, _) => &["panel-health", "health-summary", "health-area-android", "health-fix-android-images"],
            (PaneId::Navigation, _) => &["panel-navigation", "nav-canvas", "nav-node-0", "nav-zoom-in"],
            (PaneId::Accessibility, _) => &["panel-accessibility", "a11y-search", "a11y-pick", "a11y-row-0", "a11y-hint"],
        }
    };
    for pane in PaneId::ALL {
        for android in [false, true] {
            for dark in [true, false] {
                let mut s = crate::init();
                scene(&mut s, pane, android, dark);
                let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
                settle(&mut rt);
                let what = format!("{pane:?} on {}", if android { "Android" } else { "iOS" });
                let host = info(&rt, "pane-host").unwrap_or_else(|| panic!("{what}: the sidebar")).rect;
                if crate::placement::is_page(&rt.state, pane) {
                    // A page of the left pane's bottom group (#1349): in the stage's place, left
                    // of the inspector, which has no tab for it.
                    assert!(rt.find("fleet-page-title").is_some(), "{what}: the page");
                    assert!(rt.find(&format!("sidebar-tab-{}", pane.id())).is_none(), "{what}: no tab");
                    for key in expect(pane, android) {
                        let e = info(&rt, key).unwrap_or_else(|| panic!("{what}: {key}"));
                        assert!(e.rect[0] < host[0], "{what}: {key} is in the page, not the inspector");
                    }
                    continue;
                }
                for key in expect(pane, android) {
                    let e = info(&rt, key).unwrap_or_else(|| panic!("{what}: {key}"));
                    assert!(e.rect[0] >= host[0] - 0.5, "{what}: {key} is in the sidebar");
                }
            }
        }
    }
}

/// The canvas never hosts a data view (#662): whatever pane is selected, on either platform, the
/// stage holds the device's screen and nothing of any pane, and the screen is the same size.
#[test]
fn the_canvas_never_hosts_data_views() {
    let pane_keys =
        ["pane-host", "sidebar-tabs", "requests", "log-0", "pane-log-0", "panel-network", "panel-processes", "panel-preferences"];
    for android in [false, true] {
        let mut sizes = Vec::new();
        for pane in PaneId::ALL {
            let mut s = crate::init();
            if crate::placement::is_page(&s, pane) {
                // A host page (Tooling, #1349) takes the stage's place on purpose, and no
                // inspector pane is a page: its own tests cover it.
                continue;
            }
            scene(&mut s, pane, android, true);
            let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
            settle(&mut rt);
            let stage = info(&rt, "stage").expect("the stage").rect;
            let screen = rt.presented("device-screen").expect("the screen").0;
            assert!(within(stage, screen), "{pane:?}: the device is on the stage");
            for key in pane_keys {
                if let Some(e) = info(&rt, key) {
                    assert!(e.rect[0] >= stage[0] + stage[2] - 0.5, "{pane:?}: {key} isn't in the canvas: {:?} {stage:?}", e.rect);
                }
            }
            sizes.push(screen);
        }
        assert!(sizes.windows(2).all(|w| w[0] == w[1]), "the screen never shrinks for a pane: {sizes:?}");
    }
}

/// ⌘⌥1…⌘⌥9 pick a pane by its place and ⌘⌥L and ⌘⌥N pick Logs and Network, showing the sidebar if
/// hidden; ⌘⌥R is resource mode, in the device list, and leaves the panel's pane on screen.
#[test]
fn the_keys_pick_panes() {
    let mut rt = runtime(crate::demo, (1340.0, 870.0));
    // The tenth pane (Camera) has no digit chord: its tab and the … menu pick it.
    for (i, pane) in PaneId::ALL.into_iter().enumerate().filter(|(_, p)| p.digit().is_some()) {
        rt.key(cmd_alt(char::from_digit(i as u32 + 1, 10).expect("a digit")));
        rt.frame(1.0 / 60.0);
        assert_eq!(on_screen(&rt.state), Some(pane), "⌘⌥{}", i + 1);
    }
    rt.update(|s, _| s.prefs.current.inspector.visible = false);
    rt.key(cmd_alt('l'));
    settle(&mut rt);
    assert_eq!(on_screen(&rt.state), Some(PaneId::Logs), "⌘⌥L shows the sidebar on Logs");
    rt.key(cmd_alt('n'));
    rt.frame(1.0 / 60.0);
    assert_eq!(on_screen(&rt.state), Some(PaneId::Network));
    rt.key(cmd_alt('l'));
    rt.frame(1.0 / 60.0);
    assert_eq!(on_screen(&rt.state), Some(PaneId::Logs), "a pane's key selects it; it doesn't close it");
    rt.key(cmd_alt('r'));
    settle(&mut rt);
    assert!(crate::panes::ViewItem::Resources.on(&rt.state), "resource mode, in the device list (#701)");
    assert_eq!(on_screen(&rt.state), Some(PaneId::Logs), "the panel keeps its pane");
    assert!(info(&rt, "resources-host").is_some() && info(&rt, "pane-host").is_some());
    rt.key(cmd_alt('3'));
    settle(&mut rt);
    assert!(crate::panes::ViewItem::Resources.on(&rt.state) && on_screen(&rt.state) == Some(PaneId::Network), "a pane leaves the mode on");
    assert!(rt.state.actions.is_empty(), "no key reached the device: {:?}", rt.state.actions);
    // ⌘⌥0 isn't a pane's; nothing changes.
    assert_eq!(for_key(&cmd_alt('0')), None);
}

/// The tab bar is one focus group: with a tab focused, Right and Left move to the next and the
/// previous tab and select its pane (a tab's selection follows focus), and no arrow reaches the
/// device.
#[test]
fn the_arrow_keys_move_between_tabs() {
    let mut rt = runtime(crate::demo, (1340.0, 870.0));
    press(&mut rt, "sidebar-tab-processes");
    let focused = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    // Focus on the selected tab, as Tab (with Full Keyboard Access) or VoiceOver puts it there.
    rt.update(|_, tx| tx.focus("sidebar-tab-processes", true));
    settle(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("sidebar-tab-processes"), "the selected tab has focus");
    // The tabs on the bar, left to right.
    let mut tabs: Vec<_> =
        rt.elements().into_iter().filter(|e| e.role == "tab" && e.key.as_deref().is_some_and(|k| k.starts_with("sidebar-tab-"))).collect();
    tabs.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
    let order: Vec<PaneId> = tabs
        .iter()
        .filter_map(|e| PaneId::ALL.into_iter().find(|p| e.key.as_deref() == Some(format!("sidebar-tab-{}", p.id()).as_str())))
        .collect();
    let at = order.iter().position(|p| *p == PaneId::Processes).expect("Processes is on the bar");
    let (before, after) = (order[at - 1], order[at + 1]);
    rt.state.actions.clear();
    rt.key(KeyEvent::from(Key::Right));
    settle(&mut rt);
    assert_eq!(selected(&rt.state), after, "Right: the next tab");
    assert_eq!(focused(&rt), Some(format!("sidebar-tab-{}", after.id())));
    rt.key(KeyEvent::from(Key::Left));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Left));
    settle(&mut rt);
    assert_eq!(selected(&rt.state), before, "Left twice: the tab before where it started");
    assert!(info(&rt, &format!("panel-{}", before.id())).is_some() || rt.state.debug.pane == Some(before), "its pane shows");
    assert!(rt.state.actions.iter().all(|a| matches!(a, crate::Action::Debug(_))), "no arrow reached the device: {:?}", rt.state.actions);
}

/// The toolbar's Logs button selects Logs and, pressed again, goes back to the pane before it.
#[test]
fn the_toolbar_logs_button_goes_to_logs_and_back() {
    let mut rt = runtime(crate::demo, (1340.0, 870.0));
    press(&mut rt, "sidebar-tab-storage");
    press(&mut rt, "logs-button");
    assert_eq!(on_screen(&rt.state), Some(PaneId::Logs));
    press(&mut rt, "logs-button");
    assert_eq!(on_screen(&rt.state), Some(PaneId::Storage));
}

/// A narrow sidebar puts the tabs that don't fit in a … menu; a pick there selects the pane and
/// closes the menu, the picked tab taking its place on the bar.
#[test]
fn a_narrow_sidebar_overflows_into_a_menu() {
    let mut rt = runtime(narrow_scene, (1340.0, 870.0));
    let more = info(&rt, "sidebar-tabs-more").expect("the … button");
    let host = info(&rt, "pane-host").expect("the sidebar").rect;
    assert!(within(host, more.rect), "inside the sidebar: {:?} {host:?}", more.rect);
    assert!(info(&rt, "sidebar-tab-network").is_some(), "the selected tab stays");
    assert!(info(&rt, "sidebar-tab-memory").is_none(), "Memory is in the menu");
    press(&mut rt, "sidebar-tabs-more");
    assert!(info(&rt, "sidebar-tabs-menu").is_some() && info(&rt, "sidebar-more-memory").is_some());
    press(&mut rt, "sidebar-more-memory");
    assert_eq!(selected(&rt.state), PaneId::Memory);
    assert!(info(&rt, "sidebar-tabs-menu").is_none() && !rt.state.sidebar.menu, "the pick closes the menu");
    assert!(info(&rt, "sidebar-tab-memory").is_some(), "now on the bar");
    // Every tab, and the … button, inside the sidebar.
    for e in rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("sidebar-tab-"))) {
        assert!(e.target[0] + e.target[2] <= host[0] + host[2] + 0.5, "{:?} past the sidebar: {:?}", e.key, e.target);
    }
}

/// The sidebar's width is the inspector's: resizable, saved, and by default the Network table's
/// first columns (Time to Path); the table scrolls sideways when narrower.
#[test]
fn the_sidebar_width_defaults_wide_enough_and_is_saved() {
    let rt = runtime(crate::requests::network_scene, (1340.0, 870.0));
    let host = info(&rt, "pane-host").expect("the sidebar").rect;
    assert_eq!(host[2], crate::panes::INSPECTOR_DEFAULT);
    const { assert!(crate::panes::INSPECTOR_DEFAULT - 2.0 * PAD >= 92.0 + 76.0 + 62.0 + 160.0, "Time, Method, Status and Host fit") };
    assert!(crate::panes::Side::Inspector.range().max >= 1074.0 + 2.0 * PAD, "widened, the whole table");
    let mut c = Settings::default();
    c.inspector.width = 610.0;
    let read = crate::settings::parse(&serde_json::to_string(&c).expect("json")).expect("parses");
    assert_eq!(read.inspector.width, 610.0);
}

/// Logs' and Network's data load only while their pane is on screen: selecting another pane or
/// closing the sidebar tells the panes' data nothing is shown, so the Network pane stops listing
/// (`Debug::due` is `None`) and no wake is asked for.
#[test]
fn polling_stops_when_the_pane_is_not_on_screen() {
    let mut rt = runtime(crate::requests::network_scene, (1340.0, 870.0));
    assert_eq!(rt.state.debug.pane, Some(PaneId::Network));
    press(&mut rt, "sidebar-tab-tools");
    assert_eq!(rt.state.debug.pane, Some(PaneId::Tools));
    press(&mut rt, "sidebar-tab-logs");
    assert_eq!(rt.state.debug.pane, Some(PaneId::Logs));
    rt.key(cmd_alt('i'));
    settle(&mut rt);
    assert_eq!((on_screen(&rt.state), rt.state.debug.pane), (None, None), "the sidebar closed: nothing loads");
    assert_eq!(rt.wake_deadline(), None, "and nothing wakes the window");
    rt.key(cmd_alt('n'));
    settle(&mut rt);
    assert_eq!(rt.state.debug.pane, Some(PaneId::Network));
    // Resource mode is the device list's: the panel's pane keeps loading.
    rt.key(cmd_alt('r'));
    settle(&mut rt);
    assert_eq!(rt.state.debug.pane, Some(PaneId::Network));
}

/// #718: a hidden or minimized window loads nothing, as a closed sidebar doesn't: its pane is let
/// go (Preferences releases its feed, Camera its previews) and nothing wakes the window; shown
/// again, the pane loads afresh.
#[test]
fn a_hidden_window_releases_its_pane() {
    let mut rt = runtime(crate::requests::network_scene, (1340.0, 870.0));
    assert_eq!(rt.state.debug.pane, Some(PaneId::Network));
    rt.update(|s, _| s.visible = false);
    settle(&mut rt);
    assert_eq!(on_screen(&rt.state), Some(PaneId::Network), "the sidebar still shows Network");
    assert_eq!((loading(&rt.state), rt.state.debug.pane), (None, None), "but nothing loads");
    assert_eq!(rt.wake_deadline(), None, "and nothing wakes the window");
    rt.update(|s, _| s.visible = true);
    settle(&mut rt);
    assert_eq!(rt.state.debug.pane, Some(PaneId::Network), "shown again: it loads");
}

// ----- persistence and migration ----------------------------------------------------------------

#[test]
fn the_pane_persists_per_window_and_per_pop_out() {
    let mut c = Settings { pane: Some(PaneId::Preferences), ..Settings::default() };
    c.popout_panes.insert("A1".into(), Popout { open: true, pane: PaneId::Network });
    let text = serde_json::to_string(&c).expect("json");
    assert!(text.contains(r#""pane":"preferences""#) && text.contains(r#""popout_panes":{"A1":{"open":true,"pane":"network"}}"#), "{text}");
    assert!(!text.contains("\"split\"") && !text.contains("popout_splits"), "the old fields aren't written: {text}");
    let read = crate::settings::parse(&text).expect("parses");
    assert_eq!((read.pane, read.popout_panes.clone()), (c.pane, c.popout_panes.clone()));
    // Back in a window: the selection comes back.
    let mut s = crate::init();
    crate::panes::restore(&mut s, Store::memory(read));
    assert_eq!(selected(&s), PaneId::Preferences);
}

/// #652's canvas tabs become the selected pane, opening nothing: the stream the split showed is
/// the main window's pane and each pop-out's (open, as it was); with none, the panel's old
/// section; a saved `resources` pane (#701) or one a later build names is Tools.
#[test]
fn old_split_settings_migrate_to_the_selected_pane() {
    let restore = |text: &str| {
        let mut s = crate::init();
        crate::panes::restore(&mut s, Store::memory(crate::settings::parse(text).expect("parses")));
        s
    };
    let s = restore(
        r#"{"last_tab": "storage", "inspector": {"visible": false},
            "split": {"tabs": ["logs", "network"], "active": "network", "ratio": 0.5, "orientation": "stacked"},
            "popout_splits": {"A1": {"tabs": ["logs"]}, "B2": {"tabs": ["processes"]}}}"#,
    );
    let c = &s.prefs.current;
    assert_eq!(c.pane, Some(PaneId::Network), "the stream in front");
    assert!(!c.inspector.visible, "nothing is opened: the sidebar stays hidden");
    assert_eq!(c.popout_panes["A1"], Popout { open: true, pane: PaneId::Logs });
    assert_eq!(c.popout_panes["B2"], Popout { open: false, pane: PaneId::Logs }, "a view that wasn't a stream opens nothing");
    assert_eq!(c.legacy_split, LegacySplit::default());
    let text = serde_json::to_string(c).expect("json");
    assert!(!text.contains("\"split\"") && !text.contains("popout_splits"), "{text}");
    // An inactive tab that isn't open isn't in front.
    assert_eq!(restore(r#"{"split": {"tabs": ["logs"], "active": "network"}}"#).prefs.current.pane, Some(PaneId::Logs));
    // No stream: the panel's section.
    for (tab, pane) in
        [("device", PaneId::Tools), ("network", PaneId::Network), ("storage", PaneId::Storage), ("processes", PaneId::Processes)]
    {
        assert_eq!(restore(&format!(r#"{{"last_tab": "{tab}"}}"#)).prefs.current.pane, Some(pane), "{tab}");
    }
    assert_eq!(restore(r#"{"last_tab": "logs"}"#).prefs.current.pane, Some(PaneId::Tools));
    assert_eq!(restore("{}").prefs.current.pane, Some(PaneId::Tools), "a fresh file");
    // A saved pane is kept; one this build doesn't have is Tools.
    assert_eq!(restore(r#"{"pane": "memory", "last_tab": "storage"}"#).prefs.current.pane, Some(PaneId::Memory));
    assert_eq!(restore(r#"{"pane": "resources"}"#).prefs.current.pane, Some(PaneId::Tools));
    assert_eq!(restore(r#"{"pane": "a-later-pane"}"#).prefs.current.pane, Some(PaneId::Tools));
    // Resource mode the user left on stays (#701): it isn't a pane.
    let s = restore(r#"{"resources": {"visible": true}, "split": {"tabs": ["logs"]}}"#);
    assert!(s.prefs.current.resources.visible && s.prefs.current.pane == Some(PaneId::Logs));
}

/// The a11y node keyed `key` in Rune's accessibility dump, depth first.
fn a11y_node(v: &rune::rune_json::Value, key: &str) -> Option<rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v.clone());
    }
    v["children"].as_array().into_iter().flatten().find_map(|c| a11y_node(c, key))
}

fn a11y_states(rt: &Runtime<State>, key: &str) -> Vec<String> {
    let node = a11y_node(&rt.accessibility_json(), key).unwrap_or_else(|| panic!("{key} in the accessibility tree"));
    node["states"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect()
}

/// Screen readers hear the selected tab as selected, and the others as not, on the sidebar's
/// tab bar and the request detail's: each tab list is a focus group.
#[test]
fn tabs_are_announced_as_selected() {
    let mut rt = runtime(|s| scene(s, PaneId::Network, false, true), (1340.0, 870.0));
    let has = |rt: &Runtime<State>, key: &str, state: &str| a11y_states(rt, key).iter().any(|s| s == state);
    assert!(has(&rt, "sidebar-tab-network", "selected"));
    assert!(has(&rt, "sidebar-tab-tools", "unselected"));
    assert!(!a11y_states(&rt, "sidebar-tab-network").iter().any(|s| s.contains("checked")), "a tab isn't a checkbox");
    assert!(has(&rt, "detail-tab-overview", "selected"));
    assert!(has(&rt, "detail-tab-response", "unselected"));
    press(&mut rt, "sidebar-tab-storage");
    assert!(has(&rt, "sidebar-tab-storage", "selected"));
    assert!(has(&rt, "sidebar-tab-network", "unselected"));
}

/// #662 at the narrowest: a 1000-point window with the sidebar at its 280-point minimum keeps the
/// request detail inside the window: its tabs wrap, Run and Close stay at the end, and a long URL
/// breaks rather than run past the edge.
#[test]
fn the_request_detail_stays_inside_a_narrow_window() {
    let rt = runtime(narrow_scene, (1000.0, 870.0));
    let host = info(&rt, "pane-host").expect("the sidebar").rect;
    assert!(host[0] + host[2] <= 1000.5, "the sidebar is in the window: {host:?}");
    let detail = info(&rt, "request-detail").expect("the detail").rect;
    for key in ["detail-tabs", "detail-tab-overview", "detail-tab-response", "detail-run", "detail-close", "detail-url", "detail-host"] {
        let e = info(&rt, key).unwrap_or_else(|| panic!("{key} is on screen"));
        assert!(e.rect[0] + e.rect[2] <= host[0] + host[2] + 0.5, "{key} past the sidebar: {:?} {host:?}", e.rect);
        assert!(e.rect[0] >= detail[0] - 0.5, "{key} inside the detail");
    }
    assert!(!info(&rt, "detail-url").expect("the URL").text_cut, "the URL is whole, wrapped");
    // At the minimum window's height the detail gives way: the table keeps its header and rows,
    // and the detail stays inside the window and its column. Windows' title band is taller, which
    // leaves what a window that much shorter leaves under this build's.
    use crate::window_frame::title_h_on;
    let windows_band = title_h_on(crate::host_terms::Host::Windows) - crate::panes::TITLE_H;
    for window_h in [crate::panes::MIN_WINDOW.1, crate::panes::MIN_WINDOW.1 - windows_band] {
        let mut rt = runtime(narrow_scene, (1000.0, window_h));
        let table = info(&rt, "requests-scroll").expect("the table").rect;
        assert!(table[3] >= 4.0 * 22.0 - 0.5, "{window_h}: the table has rows: {table:?}");
        let detail = info(&rt, "request-detail").expect("the detail").rect;
        let column = info(&rt, "requests").expect("the requests column").rect;
        assert!(detail[1] + detail[3] <= window_h + 0.5, "{window_h}: the detail is in the window: {detail:?}");
        assert!(detail[1] + detail[3] <= column[1] + column[3] + 0.5, "{window_h}: the detail is in its column: {detail:?} {column:?}");
        // Some of the body shows below the tabs, at the top or once scrolled: tabs taller than
        // what the detail leaves must not stay pinned over it (#2055).
        let (x, y) = (detail[0] + detail[2] / 2.0, detail[1] + detail[3] / 2.0);
        for _ in 0..8 {
            let shown = |rt: &Runtime<State>| {
                let detail = info(rt, "request-detail")?.rect;
                let tabs = info(rt, "detail-tabs")?.rect;
                let url = info(rt, "detail-url")?.rect;
                let (top, bottom) = ((tabs[1] + tabs[3]).max(detail[1]), detail[1] + detail[3]);
                (url[1] + url[3] > top + 4.0 && url[1] < bottom - 4.0).then_some(())
            };
            if shown(&rt).is_some() {
                break;
            }
            rt.wheel(x, y, -40.0);
            settle(&mut rt);
        }
        let tabs = info(&rt, "detail-tabs").expect("the tabs").rect;
        let url = info(&rt, "detail-url").expect("the URL").rect;
        let detail = info(&rt, "request-detail").expect("the detail").rect;
        assert!(
            url[1] + url[3] > (tabs[1] + tabs[3]).max(detail[1]) + 4.0 && url[1] < detail[1] + detail[3] - 4.0,
            "{window_h}: the URL shows under the tabs inside the detail: {url:?} {tabs:?} {detail:?}"
        );
    }
}

/// The Certificates pane is the device's half: simee's CA itself is the host's, so its line links
/// to the Settings window's Network page (#1372), opening it there or turning it to that page.
#[test]
fn the_certificates_pane_links_to_the_hosts_ca_in_settings() {
    fn fake(_: &mut sim_api::Session, method: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        match method {
            "inspect_ca" => Ok(serde_json::json!({"ca": null, "directory": "/state/inspect", "devices": []})),
            other => Err(format!("unexpected {other}")),
        }
    }
    let mut rt = crate::registry::testing::window(|s| {
        scene(s, PaneId::Certificates, false, true);
        s.settings_ui.call = Some(fake);
    });
    press(&mut rt, "certs-ca-settings");
    let page = |rt: &Runtime<State>| rt.state.settings_ui.inline.as_ref().map(|m| m.page);
    assert_eq!(page(&rt), Some(crate::settings_window::Page::Network), "opens on the Network page");
    press(&mut rt, "settings-tab-general");
    assert_eq!(rt.state.prefs.current.settings_page, "", "the General page is kept as the page last left");
    crate::settings_window::close(&mut rt.state);
    rt.update(|s, tx| {
        crate::settings_window::open(s, tx);
    });
    settle(&mut rt);
    assert_eq!(page(&rt), Some(crate::settings_window::Page::General), "the window reopens where it was left");
    rt.update(|s, tx| crate::settings_window::open_on(s, tx, crate::settings_window::Page::Network));
    settle(&mut rt);
    assert_eq!(page(&rt), Some(crate::settings_window::Page::Network), "an open window turns to the page");
}

/// A Certificates listing that failed shows its error, not "Reading…" under it: nothing is being
/// read until Reload (#685).
#[test]
fn a_failed_certificates_listing_shows_its_error_not_reading() {
    for android in [false, true] {
        let mut s = crate::init();
        scene(&mut s, PaneId::Certificates, android, true);
        s.debug.certs.clear();
        let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
        settle(&mut rt);
        assert!(info(&rt, "certs-loading").is_some(), "a listing on its way says so");
        rt.state.debug.certs.error = Some("adb: device offline".into());
        rt.invalidate();
        settle(&mut rt);
        assert!(info(&rt, "certs-error").is_some(), "the error shows");
        assert!(info(&rt, "certs-loading").is_none(), "and nothing claims to be reading");
    }
}

/// A device the stock emulator runs, selected, with no screen on the stage (#4023).
fn stock_device(simee: bool) -> State {
    let mut s = crate::init();
    let info = crate::android_info(
        "lane",
        sim_core::form_factor::FormFactor::Phone,
        "android-36;google_apis",
        sim_core::device::DeviceState::Booted,
    );
    s.devices.push(info.clone());
    s.selected = Some("lane".into());
    let running =
        sim_android::RunningInstance { pid: 1, avd_name: "lane".into(), console_port: 5610, adb_port: 5611, avd_dir: None, simee };
    s.scan.android = Some(sim_android::Device { info, avd: None, load_error: None, running: Some(running) });
    s
}

/// A device in the stock emulator answers over adb: its Logs, Processes, Accessibility and the rest
/// load, and only the panes that need simee's own emulator say so and offer Restart with simee (#4023).
#[test]
fn a_stock_emulator_device_gets_the_panes_that_work_over_adb() {
    let s = stock_device(false);
    assert_eq!(s.data_target(), Some(("lane".to_owned(), true)), "the data calls aim at it");
    for pane in [PaneId::Logs, PaneId::Processes, PaneId::Accessibility, PaneId::Memory, PaneId::Network, PaneId::Storage] {
        assert_eq!(why_empty(&s, pane), None, "{pane:?} works over adb");
    }
    for pane in [PaneId::Camera, PaneId::Performance, PaneId::Storyboard] {
        let why = why_empty(&s, pane).unwrap_or_else(|| panic!("{pane:?} needs simee's emulator"));
        assert!(why.contains("simee's own emulator") && !why.contains("Boot"), "{why}");
    }
    let mut s = s;
    s.prefs.current.pane = Some(PaneId::Camera);
    s.debug.pane = Some(PaneId::Camera);
    let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
    settle(&mut rt);
    assert!(rt.find("restart-with-simee").is_some(), "the pane offers Restart with simee, as the stage does");
}

/// A device nothing runs says to boot it; one simee's own emulator runs, or a boot from here is
/// bringing up, says it is starting (#4023).
#[test]
fn a_device_says_boot_only_when_nothing_runs_it() {
    let mut s = stock_device(true);
    assert_eq!(s.data_target(), None);
    assert_eq!(why_empty(&s, PaneId::Logs).as_deref(), Some("Starting lane: its logs show once its screen is up"));
    s.scan.android = None;
    assert_eq!(s.data_target(), None);
    assert_eq!(why_empty(&s, PaneId::Logs).as_deref(), Some("Boot lane to see its logs here"));
    assert!(why_empty(&s, PaneId::Accessibility).is_some_and(|w| w.starts_with("Boot")));
}

/// Pick outlines on the stage's screen: on a stock-emulator device, which has none here, it is off
/// and says why (#4023).
#[test]
fn pick_is_off_with_a_note_where_there_is_no_screen() {
    let mut s = stock_device(false);
    s.prefs.current.pane = Some(PaneId::Accessibility);
    s.debug.pane = Some(PaneId::Accessibility);
    let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
    settle(&mut rt);
    let note = info(&rt, "a11y-pick-note").and_then(|e| e.text).expect("the note");
    assert!(note.contains("simee's emulator"), "{note}");
    press(&mut rt, "a11y-pick");
    assert!(!rt.state.debug.a11y.pick, "pressing it toggles nothing");
    // With a screen showing, there is no note and Pick works.
    let mut rt = runtime(|s| scene(s, PaneId::Accessibility, true, true), (1340.0, 870.0));
    assert!(info(&rt, "a11y-pick-note").is_none());
    press(&mut rt, "a11y-pick");
    assert!(rt.state.debug.a11y.pick);
}

static STOCK_CALLS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn stock_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
    let device = params["device"].as_str().unwrap_or_default().to_owned();
    STOCK_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), device));
    match method {
        "logs" => Ok(serde_json::json!(["lane line"])),
        "processes" => Ok(
            serde_json::json!([{"pid": 7, "ppid": 1, "name": "zygote64", "cpu": 0.5, "rss_kb": 1000, "elapsed": "00:10", "path": "/system/bin/app_process64"}]),
        ),
        "mem_artifacts" => Err("no store".into()),
        _ => Ok(serde_json::json!({})),
    }
}

/// Drives the panes of a stock-emulator device through the window's poll and a stand-in API: each
/// call goes out for the device, its rows render, and a failed artifact listing shows in Memory.
#[test]
fn a_stock_emulator_devices_panes_call_the_api_and_render_rows() {
    let mut s = stock_device(false);
    s.debug.start_with(std::sync::Arc::new(|| {}), stock_call);
    let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
    rt.poll = Some(crate::poll);
    let wait = |rt: &mut Runtime<State>, key: &str| {
        let start = std::time::Instant::now();
        while info(rt, key).is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "{key} renders");
            rt.frame(1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    for (pane, key, method) in [
        (PaneId::Logs, "pane-log-0", "logs"),
        (PaneId::Processes, "process-0", "processes"),
        (PaneId::Accessibility, "panel-accessibility", "watch"),
        (PaneId::Memory, "mem-artifacts-error", "mem_artifacts"),
    ] {
        rt.state.prefs.current.pane = Some(pane);
        wait(&mut rt, key);
        let calls = STOCK_CALLS.lock().expect("calls").clone();
        assert!(calls.contains(&(method.to_owned(), "lane".to_owned())), "{pane:?}: {method} for lane: {calls:?}");
    }
    assert!(info(&rt, "pane-no-device-note").is_none(), "no pane tells to boot it");
}

/// Android's Memory pane has the tools and the kept artifacts, and no text names a closed issue (#4023).
#[test]
fn the_memory_pane_is_the_same_on_android_and_names_no_issue() {
    for android in [false, true] {
        let mut s = crate::init();
        scene(&mut s, PaneId::Memory, android, true);
        let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
        settle(&mut rt);
        for key in ["mem-heap-0", "mem-leaks-0", "mem-regions-0", "mem-artifact-0"] {
            assert!(rt.find(key).is_some(), "android={android}: {key}");
        }
        for e in rt.elements() {
            let said = format!("{} {}", e.text.unwrap_or_default(), e.help.unwrap_or_default());
            assert!(!said.contains("#415") && !said.contains("#686"), "android={android}: {said}");
        }
    }
}
