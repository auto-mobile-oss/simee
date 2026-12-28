use std::sync::Mutex;

use rune::{Env, Key, KeyEvent, Runtime};

use super::*;
use crate::registry::testing::{info, press, settle, window};

/// The calls the fake API got, in order; tests that read it take [`SERIAL`] first.
static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
static SERIAL: Mutex<()> = Mutex::new(());

/// A tooling policy kept in memory, answering as `tooling_policy` and `tooling_pin` do.
static POLICY: Mutex<Option<Value>> = Mutex::new(None);

/// What `inspect_ca` answers; `None` is [`ca_report`], a string a refusal.
static CA: Mutex<Option<Value>> = Mutex::new(None);

/// A host whose CA one live inspection and one leftover were given (the leftover an older CA).
fn ca_report() -> Value {
    json!({
        "ca": {"label": "simee inspection CA 1a2b", "subject": "CN=simee inspection CA 1a2b, O=simee",
            "sha256": "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0",
            "expires": "2027-12-31", "expired": false, "certificate": "/state/inspect/ca.pem"},
        "directory": "/state/inspect",
        "devices": [
            {"platform": "android", "device": "pixel", "inspecting": true, "pid": 7, "proxy_port": 50123, "current": true},
            {"platform": "ios", "device": "ABCD", "inspecting": false, "pid": 8, "proxy_port": 50200, "current": false},
        ],
    })
}

fn fresh_policy() -> Value {
    json!({
        "policy": {"download": "ask", "apply": "ask", "delete": "ask", "window": null},
        "effective": {"download": "ask", "apply": "ask", "delete": "ask"},
        "lock": {"path": "/state/tooling/simee-tooling.lock", "exists": false, "packages": null},
        "pins": [],
    })
}

fn fake(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
    CALLS.lock().expect("calls").push((method.to_owned(), params.clone()));
    let mut slot = POLICY.lock().expect("policy");
    let policy = slot.get_or_insert_with(fresh_policy);
    match method {
        "inspect_ca" => match CA.lock().expect("ca").clone() {
            Some(Value::String(why)) => Err(why),
            Some(v) => Ok(v),
            None => Ok(ca_report()),
        },
        "tooling_policy" => {
            for class in ["download", "apply", "delete"] {
                if let Some(mode) = params[class].as_str() {
                    if mode == "bogus" {
                        return Err(format!("{class}: bogus isn't ask, auto or never"));
                    }
                    policy["policy"][class] = json!(mode);
                    // No lock file: auto still asks.
                    policy["effective"][class] = json!(if mode == "auto" { "ask" } else { mode });
                }
            }
            if let Some(w) = params["window"].as_str() {
                policy["policy"]["window"] = if w == "none" { Value::Null } else { json!(w) };
            }
            Ok(policy.clone())
        }
        "tooling_pin" => {
            let item = params["item"].as_str().unwrap_or_default().to_owned();
            let pins = policy["pins"].as_array_mut().expect("pins");
            pins.retain(|p| p != &item);
            if params["unpin"] != true {
                pins.push(json!(item));
            }
            Ok(json!({"item": item, "pinned": params["unpin"] != true, "pins": pins.clone()}))
        }
        other => Err(format!("unexpected {other}")),
    }
}

/// The demo window with the fake API for the Tooling page, its calls and policy cleared.
fn demo_window() -> Runtime<State> {
    CALLS.lock().expect("calls").clear();
    *POLICY.lock().expect("policy") = None;
    *CA.lock().expect("ca") = None;
    let mut rt = window(crate::demo);
    rt.update(|s, _| s.settings_ui.call = Some(fake));
    rt
}

fn cmd(rt: &mut Runtime<State>, c: char) {
    let mut e = KeyEvent::from(Key::Command(c));
    e.mods.cmd = true;
    rt.key(e);
    settle(rt);
}

fn model(rt: &Runtime<State>) -> &Model {
    rt.state.settings_ui.inline.as_ref().expect("the Settings window is open")
}

/// Scrolls `key` into view in its page, then clicks it.
fn press_seen(rt: &mut Runtime<State>, key: &str) {
    let k = key.to_owned();
    rt.update(move |_, tx| tx.scroll_into_view(k.clone()));
    settle(rt);
    press(rt, key);
}

/// Types `text` into a field (focused by a click), then saves it with Return.
fn type_into(rt: &mut Runtime<State>, key: &str, text: &str, at: fn(&mut Model) -> &mut TextEdit) {
    press_seen(rt, key);
    assert!(
        info(rt, key).is_some_and(|f| f.focused),
        "{key} has the focus after a click: {:?} in {:?} at {:?}",
        info(rt, key).map(|f| f.rect),
        info(rt, "settings-frame").map(|f| f.rect),
        rt.find(key)
    );
    let text = text.to_owned();
    rt.update(move |s, _| {
        if let Some(m) = s.settings_ui.inline.as_mut() {
            *at(m) = TextEdit::new(text.clone());
        }
    });
    rt.key(KeyEvent::from(Key::Enter));
    settle(rt);
}

fn a11y_node(v: &rune::rune_json::Value, key: &str) -> Option<rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v.clone());
    }
    v["children"].as_array().into_iter().flatten().find_map(|c| a11y_node(c, key))
}

/// Whether the element `key` is announced in `state` (`checked`, `selected`, `disabled`…).
fn has(rt: &Runtime<State>, key: &str, state: &str) -> bool {
    let node = a11y_node(&rt.accessibility_json(), key).unwrap_or_else(|| panic!("{key} in the accessibility tree"));
    node["states"].as_array().into_iter().flatten().any(|s| s == state)
}

fn calls() -> Vec<(String, Value)> {
    CALLS.lock().expect("calls").clone()
}

#[test]
fn command_comma_opens_it_once_and_escape_closes_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    assert!(info(&rt, "settings-frame").is_none(), "closed at start");
    cmd(&mut rt, ',');
    assert!(info(&rt, "settings-frame").is_some(), "⌘, opens it");
    assert_eq!(info(&rt, "settings-title").and_then(|t| t.text).as_deref(), Some("General"), "titled by its page");
    assert!(has(&rt, "settings-tab-general", "selected"), "the toolbar marks the open page");
    assert!(has(&rt, "settings-tab-layout", "unselected"));
    // Again: it's already open, so nothing new opens and nothing closes.
    cmd(&mut rt, ',');
    assert!(info(&rt, "settings-frame").is_some());
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    assert!(info(&rt, "settings-frame").is_none(), "Escape closes it");
    // ⌘W too.
    cmd(&mut rt, ',');
    cmd(&mut rt, 'w');
    assert!(!rt.state.settings_ui.is_open());
}

#[test]
fn the_left_panes_settings_entry_opens_it_and_shows_it_is_open() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    let entry = info(&rt, "settings-toggle").expect("the Settings entry in the bottom group");
    assert!(!has(&rt, "settings-toggle", "checked"));
    assert!(entry.help.as_deref().is_some_and(|h| h.contains("⌘,")), "{:?}", entry.help);
    press(&mut rt, "settings-toggle");
    assert!(rt.state.settings_ui.is_open());
    // Drawn over the window, it makes the rest inert; open in its own window, the entry shows it.
    rt.update(|s, _| {
        s.settings_ui.inline = None;
        s.settings_ui.hub.borrow_mut().open = true;
    });
    settle(&mut rt);
    assert!(has(&rt, "settings-toggle", "checked"), "pressed while open");
}

#[test]
fn it_reopens_on_the_page_last_left_and_titles_each_page() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-android");
    assert_eq!(model(&rt).page, Page::Android);
    assert_eq!(info(&rt, "settings-title").and_then(|t| t.text).as_deref(), Some("Android"));
    assert!(info(&rt, "settings-page-android").is_some());
    assert_eq!(rt.state.prefs.current.settings_page, "android", "kept in the settings");
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    cmd(&mut rt, ',');
    assert_eq!(model(&rt).page, Page::Android, "reopens where it was left");
    press(&mut rt, "settings-tab-general");
    assert_eq!(rt.state.prefs.current.settings_page, "", "the first page is the default, stored as none");
    for p in Page::ALL {
        assert_eq!(Page::named(p.id()), p);
    }
    assert_eq!(Page::named("gone"), Page::General, "a page this build lacks opens the first");
}

#[test]
fn the_screenshot_folder_must_be_absolute_and_empty_is_the_desktop() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    type_into(&mut rt, "settings-screenshot-dir", "Pictures/shots", |m| &mut m.shots);
    assert_eq!(rt.state.prefs.current.screenshot_dir, None, "refused");
    let why = info(&rt, "settings-screenshot-dir-error").and_then(|e| e.text).expect("says why");
    assert!(why.contains("isn't an absolute path"), "{why}");
    // An absolute path on this host (Windows wants a drive).
    let shots = if cfg!(windows) { r"C:\shots" } else { "/tmp/shots" };
    type_into(&mut rt, "settings-screenshot-dir", shots, |m| &mut m.shots);
    assert_eq!(rt.state.prefs.current.screenshot_dir, Some(PathBuf::from(shots)));
    assert!(info(&rt, "settings-screenshot-dir-error").is_none());
    assert_eq!(rt.state.status.as_deref(), Some(format!("Screenshots save to {shots}").as_str()));
    press(&mut rt, "settings-screenshot-desktop");
    assert_eq!(rt.state.prefs.current.screenshot_dir, None, "Use the Desktop clears it");
    assert_eq!(model(&rt).shots.text, "");
    assert!(has(&rt, "settings-screenshot-desktop", "disabled"), "nothing left to clear");
}

#[test]
fn the_device_list_order_is_chosen_from_the_lists_sorts() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    assert!(has(&rt, "settings-sort-recent", "checked"), "the default");
    press(&mut rt, "settings-sort-name");
    assert_eq!(rt.state.prefs.current.device_sort, "name");
    assert_eq!(crate::list::sort(&rt.state).id, "name", "the list sorts by it");
    assert!(has(&rt, "settings-sort-name", "checked"));
}

/// #1642: the Android page chooses emu's renderer for the window's boots: Metal makes them pass
/// `-gpu metal` (frames come as IOSurfaces, drawn zero-copy), Default takes it away. Kept in the
/// settings; off macOS the choice is shown but can't be made. (The process-wide flag it sets is
/// left unchecked here: every test window's start sets it from its own settings, in parallel;
/// `android::tests` checks the flags.)
#[test]
fn the_android_page_chooses_the_metal_renderer_for_boots() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-android");
    assert!(has(&rt, "settings-android-gpu-default", "checked"), "the default renderer unless set");
    assert!(info(&rt, "settings-android-gpu-note").is_some());
    if !cfg!(target_os = "macos") {
        assert!(has(&rt, "settings-android-gpu-metal", "disabled"), "no Metal renderer off macOS");
        return;
    }
    press(&mut rt, "settings-android-gpu-metal");
    assert!(rt.state.prefs.current.android_gpu_metal, "kept in the settings");
    assert!(has(&rt, "settings-android-gpu-metal", "checked"));
    assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("-gpu metal")), "{:?}", rt.state.status);
    press(&mut rt, "settings-android-gpu-default");
    assert!(!rt.state.prefs.current.android_gpu_metal);
}

/// The Android page's SDK folder button runs the empty state's picker: the dialog, then
/// `tooling_sdk {path}`; the answer and the variable that wins show under it.
#[test]
fn the_android_page_picks_the_sdk_folder() {
    fn call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        assert_eq!(method, "tooling_sdk");
        assert_eq!(params["path"], "/opt/sdk");
        Ok(json!({}))
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.state.sdk_pick = crate::empty_state::SdkPick::with(|_| Ok(Some("/opt/sdk".into())), call);
    rt.state.sdk_pick.env_note = Some("ANDROID_HOME is set and wins over a saved folder".into());
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-android");
    assert!(info(&rt, "settings-android-sdk-note").is_some());
    assert!(info(&rt, "settings-android-sdk-now").is_some(), "the SDK in use, or that none is");
    assert!(info(&rt, "settings-android-sdk-env").is_some(), "the winning variable is named");
    assert!(info(&rt, "settings-android-sdk-said").is_none(), "nothing picked yet");
    press(&mut rt, "settings-android-sdk-choose");
    for _ in 0..200 {
        if crate::empty_state::drain(&mut rt.state) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(rt.state.sdk_pick.message.as_deref(), Some("Saved /opt/sdk as the Android SDK location."));
    settle(&mut rt);
    assert!(info(&rt, "settings-android-sdk-said").is_some(), "the answer is on the page");
}

#[test]
fn the_layout_changes_at_once_unless_simee_layout_chose_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-layout");
    assert!(has(&rt, "settings-layout-rail", "checked"));
    assert!(info(&rt, "settings-layout-grid").is_none(), "only the supported layouts are offered");
    press(&mut rt, "settings-layout-tabs");
    assert_eq!(rt.state.layout, Layout::Tabs, "applied now");
    assert_eq!(rt.state.prefs.current.layout, "tabs");
    // Through the layouts' own `choose` (#1533): the open page stays when the new layout has it,
    // and Tooling is a page in both layouts offered here (#1349).
    rt.update(|s, _| s.layouts.page = Some(crate::sidebar::PaneId::Tooling));
    press(&mut rt, "settings-layout-rail");
    assert_eq!((rt.state.layout, rt.state.prefs.current.layout.as_str()), (Layout::Rail, "rail"));
    assert_eq!(rt.state.layouts.page, Some(crate::sidebar::PaneId::Tooling), "the rail has the Tooling page too");
    press(&mut rt, "settings-layout-tabs");
    assert_eq!((rt.state.layout, rt.state.layouts.page), (Layout::Tabs, Some(crate::sidebar::PaneId::Tooling)), "and back to tabs");
    press(&mut rt, "settings-layout-rail");
    // With SIMEE_LAYOUT set, the choice is kept for later and the window keeps its layout.
    rt.update(|s, _| s.settings_ui.layout_env = Some("panes".into()));
    rt.update(|s, _| s.layout = Layout::Panes);
    settle(&mut rt);
    let env = info(&rt, "settings-layout-env").and_then(|e| e.text).expect("says the variable wins");
    assert!(env.contains("SIMEE_LAYOUT=panes"), "{env}");
    press(&mut rt, "settings-layout-tabs");
    assert_eq!(rt.state.layout, Layout::Panes);
    assert_eq!(rt.state.prefs.current.layout, "tabs");
    assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("SIMEE_LAYOUT=panes chooses the layout")), "{:?}", rt.state.status);
}

#[test]
fn the_offered_layouts_are_kept_by_their_ids() {
    for l in LAYOUTS {
        assert_eq!(Layout::saved(l.id()), l, "{l:?} is kept by the settings");
    }
    for l in [Layout::Panes, Layout::Rail, Layout::Grid, Layout::Tabs, Layout::Placed] {
        assert_eq!(Layout::named(l.id()), l, "{l:?} round-trips by its id");
    }
}

#[test]
fn pane_defaults_reset_widths_sections_and_hidden_devices() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.update(|s, _| {
        let c = &mut s.prefs.current;
        c.sidebar.width = 300.0;
        c.inspector.width = 500.0;
        c.tool_layout.set_collapsed("audio", true);
        c.tool_layout.set_hidden("location", true);
        c.tool_layout.toggle_favorite("rotate");
        c.hidden_devices = vec!["A2".into()];
        c.hidden_groups = vec!["platform:android".into()];
    });
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-layout");
    assert_eq!(info(&rt, "settings-show-hidden").and_then(|e| e.label).as_deref(), Some("Show 2 hidden in the list"));
    // Each reset and showing the hidden devices ask first; Cancel changes nothing.
    press(&mut rt, "settings-reset-widths");
    assert!(info(&rt, "tool-confirm-sheet").is_some(), "resetting the widths asks");
    assert_eq!(rt.state.prefs.current.sidebar.width, 300.0, "not before Run");
    press(&mut rt, "tool-confirm-yes");
    press(&mut rt, "settings-reset-sections");
    assert!(info(&rt, "tool-confirm-sheet").is_some(), "the reset asks");
    press(&mut rt, "tool-confirm-cancel");
    assert!(info(&rt, "tool-confirm-sheet").is_none() && info(&rt, "settings-frame").is_some(), "Cancel keeps the window");
    assert!(!rt.state.prefs.current.tool_layout.hidden.is_empty(), "Cancel resets nothing");
    press(&mut rt, "settings-reset-sections");
    press(&mut rt, "tool-confirm-yes");
    press(&mut rt, "settings-show-hidden");
    let body = info(&rt, "tool-confirm-body").and_then(|e| e.text).expect("the question");
    assert!(body.contains("hidden device"), "{body}");
    // Escape cancels the question, not the window.
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    assert!(info(&rt, "tool-confirm-sheet").is_none() && info(&rt, "settings-frame").is_some());
    assert_eq!(rt.state.prefs.current.hidden_devices, ["A2"], "Escape shows nothing");
    press(&mut rt, "settings-show-hidden");
    press(&mut rt, "tool-confirm-yes");
    let c = &rt.state.prefs.current;
    assert_eq!((c.sidebar.width, c.inspector.width), (0.0, 0.0), "default widths");
    assert!(c.tool_layout.collapsed.is_empty() && c.tool_layout.hidden.is_empty() && c.tool_layout.order.is_empty());
    assert_eq!(c.tool_layout.favorites, ["rotate"], "pinned tools stay");
    assert!(c.hidden_devices.is_empty() && c.hidden_groups.is_empty());
    // Nothing left to reset: each button says so by being off.
    for key in ["settings-reset-widths", "settings-reset-sections", "settings-show-hidden"] {
        assert!(has(&rt, key, "disabled"), "{key}");
    }
}

#[test]
fn console_ports_are_checked_as_emu_checks_them() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    press(&mut rt, "settings-tab-android");
    type_into(&mut rt, "settings-emu-ports", "5701-5798", |m| &mut m.ports);
    let why = info(&rt, "settings-emu-ports-error").and_then(|e| e.text).expect("says why");
    assert!(why.contains("must be even") && !why.contains("SIMEE_EMU_PORTS="), "{why}");
    assert_eq!(rt.state.prefs.current.emu_ports, None, "refused");
    type_into(&mut rt, "settings-emu-ports", "5700-5798", |m| &mut m.ports);
    assert_eq!(rt.state.prefs.current.emu_ports.as_deref(), Some("5700-5798"));
    assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("next start")), "{:?}", rt.state.status);
    type_into(&mut rt, "settings-emu-ports", "", |m| &mut m.ports);
    assert_eq!(rt.state.prefs.current.emu_ports, None, "empty is stock's range");
}

#[test]
fn the_tooling_policy_is_read_and_set_through_the_api() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    assert!(calls().is_empty(), "nothing is read until the page opens");
    press(&mut rt, "settings-tab-tooling");
    assert_eq!(calls(), [("tooling_policy".to_owned(), json!({}))], "opening the page reads the policy");
    assert!(has(&rt, "settings-policy-download-ask", "checked"));
    press(&mut rt, "settings-policy-download-auto");
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"download": "auto"}))));
    assert!(has(&rt, "settings-policy-download-auto", "checked"));
    let note = info(&rt, "settings-policy-download-note").and_then(|e| e.text).expect("a note");
    assert!(note.contains("Set to auto, it asks for now") && note.contains("lock file"), "{note}");
    // A refusal is shown as the API said it.
    rt.update(|s, _| {
        if let Some(m) = s.settings_ui.inline.as_mut() {
            m.policy.set("apply", "bogus");
        }
    });
    settle(&mut rt);
    let e = info(&rt, "settings-policy-error").and_then(|e| e.text).expect("the refusal");
    assert!(e.contains("bogus isn't ask, auto or never"), "{e}");
    // The maintenance window, then cleared.
    type_into(&mut rt, "settings-policy-window", "01:00-04:00", |m| &mut m.window);
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"window": "01:00-04:00"}))));
    assert!(info(&rt, "settings-policy-error").is_none(), "a call that worked clears the refusal");
    press_seen(&mut rt, "settings-policy-window-clear");
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"window": "none"}))));
}

fn shown(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).and_then(|e| e.text).unwrap_or_else(|| panic!("{key} shows a line"))
}

/// The Network page is the host's half of HTTPS inspection (#1372): the CA every device is given and
/// each device given it, read through `inspect_ca` with no device when the page opens and on Refresh.
#[test]
fn the_network_page_shows_the_hosts_inspection_ca_and_the_devices_given_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    assert!(calls().is_empty(), "nothing is read until the page opens");
    press(&mut rt, "settings-tab-network");
    assert_eq!(model(&rt).page, Page::Network);
    assert_eq!(calls(), [("inspect_ca".to_owned(), json!({}))], "opening the page reads the CA, naming no device");
    assert_eq!(shown(&rt, "settings-ca-name"), "simee inspection CA 1a2b");
    assert_eq!(
        shown(&rt, "settings-ca-sha256"),
        "SHA-256 F1:7C:96:5E:96:13:2E:56:9F:89:73:DA:92:9C:0C:14 38:0C:63:75:3A:5C:57:9D:C1:F9:D0:B0:3C:61:4B:F0",
        "in halves, so it wraps"
    );
    assert_eq!(shown(&rt, "settings-ca-expires"), "Expires 2027-12-31");
    assert!(shown(&rt, "settings-ca-file").contains("/state/inspect/ca.pem"));
    assert_eq!(shown(&rt, "settings-ca-device-android-pixel"), "pixel (Android)");
    assert_eq!(shown(&rt, "settings-ca-device-android-pixel-state"), "Inspecting through its proxy on 127.0.0.1:50123");
    let stale = shown(&rt, "settings-ca-device-ios-ABCD-state");
    assert!(stale.contains("Left over") && stale.contains("Clean up") && stale.contains("an older CA"), "{stale}");
    press_seen(&mut rt, "settings-ca-refresh");
    assert_eq!(calls().len(), 2, "Refresh reads it again");
    press(&mut rt, "settings-tab-general");
    press(&mut rt, "settings-tab-network");
    assert_eq!(calls().len(), 2, "coming back shows what was read");
}

/// Before any inspection there is no CA: the page says what makes one and that no device has it,
/// and a refusal shows as the API said it.
#[test]
fn with_no_ca_yet_the_network_page_says_what_makes_one() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    *CA.lock().expect("ca") = Some(json!({"ca": null, "directory": "/state/inspect", "devices": [], "note": "none yet"}));
    rt.update(|s, _| s.prefs.current.settings_page = "network".into());
    cmd(&mut rt, ',');
    assert_eq!(calls(), [("inspect_ca".to_owned(), json!({}))], "opening on the page reads it");
    assert!(shown(&rt, "settings-ca-none").contains("Inspect HTTPS"), "{}", shown(&rt, "settings-ca-none"));
    assert!(info(&rt, "settings-ca-sha256").is_none());
    assert!(shown(&rt, "settings-ca-devices-none").contains("No device"));
    *CA.lock().expect("ca") = Some(json!("no state directory for the simee CA: set HOME or SIMEE_STATE_DIR"));
    press_seen(&mut rt, "settings-ca-refresh");
    assert!(shown(&rt, "settings-ca-error").contains("no state directory"));
}

#[test]
fn deleting_automatically_asks_first_and_the_other_classes_dont() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.update(|s, _| s.prefs.current.settings_page = "tooling".into());
    cmd(&mut rt, ',');
    press(&mut rt, "settings-policy-download-auto");
    assert!(info(&rt, "tool-confirm-sheet").is_none(), "download: auto is made at once");
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"download": "auto"}))));
    press_seen(&mut rt, "settings-policy-delete-auto");
    assert!(info(&rt, "tool-confirm-sheet").is_some(), "delete: auto asks");
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"download": "auto"}))), "nothing sent yet");
    press(&mut rt, "tool-confirm-cancel");
    assert!(has(&rt, "settings-policy-delete-ask", "checked"), "Cancel keeps ask");
    press_seen(&mut rt, "settings-policy-delete-auto");
    press(&mut rt, "tool-confirm-yes");
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"delete": "auto"}))));
    assert!(has(&rt, "settings-policy-delete-auto", "checked"));
    // Back to ask or never doesn't ask.
    press_seen(&mut rt, "settings-policy-delete-never");
    assert!(info(&rt, "tool-confirm-sheet").is_none());
    assert_eq!(calls().last(), Some(&("tooling_policy".to_owned(), json!({"delete": "never"}))));
}

/// Opening on the Tooling page queues the policy read for the window's worker: `tooling_policy`
/// scans the SDK and every AVD, so `open` never calls it on the UI thread.
#[test]
fn open_makes_no_api_call_and_the_read_waits_for_the_worker() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.update(|s, _| s.prefs.current.settings_page = "tooling".into());
    rt.update(open);
    assert!(calls().is_empty(), "open called the API inline: {:?}", calls());
    assert_eq!(model(&rt).policy.queued, [("tooling_policy".to_owned(), json!({}))], "queued");
    assert!(model(&rt).policy.busy(), "the page shows it reading");
    // With no worker (a test has no waker), the main window's poll makes it.
    settle(&mut rt);
    assert_eq!(calls(), [("tooling_policy".to_owned(), json!({}))]);
    assert!(has(&rt, "settings-policy-download-ask", "checked"));
}

/// The thread each call ran on.
static THREADS: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

fn on_thread(_: &mut Session, _: &str, _: &Value) -> Result<Value, String> {
    THREADS.lock().expect("threads").push(std::thread::current().name().map(str::to_owned));
    Ok(fresh_policy())
}

#[test]
fn calls_made_before_the_worker_starts_run_on_it() {
    THREADS.lock().expect("threads").clear();
    let mut p = Policy::with_call(on_thread);
    p.read();
    assert!(THREADS.lock().expect("threads").is_empty(), "queued, not called");
    let (tx, rx) = mpsc::channel();
    p.connect(Arc::new(move || {
        let _ = tx.send(());
    }));
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the worker ran it and woke the window");
    assert_eq!(*THREADS.lock().expect("threads"), [Some("simee-settings".to_owned())]);
    assert!(p.tick() && p.report.is_some() && !p.busy());
    assert!(p.queued.is_empty());
}

/// The Settings window isn't a window panes move to (#1459): pop-outs list the main window and
/// each other, and a drop finds only those.
#[test]
fn the_settings_window_is_no_pop_out_target() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    assert!(rt.state.settings_ui.is_open());
    let hub = rt.state.popouts.hub.borrow();
    assert!(hub.windows_for(crate::windows::MAIN).is_empty(), "{:?}", hub.windows_for(crate::windows::MAIN));
    assert_eq!(hub.windows_for("popout-1"), [(crate::windows::MAIN.to_owned(), "Main Window".to_owned())]);
}

#[test]
fn closing_the_main_window_closes_the_settings_window() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    cmd(&mut rt, ',');
    rt.state.settings_ui.hub.borrow_mut().open = true;
    rt.update(crate::popout::on_main_close);
    assert!(!rt.state.settings_ui.is_open());
}

#[test]
fn pins_are_added_and_released_and_the_policy_read_again() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.update(|s, _| s.prefs.current.settings_page = "tooling".into());
    cmd(&mut rt, ',');
    assert!(info(&rt, "settings-pins-none").is_some());
    type_into(&mut rt, "settings-pin", " platform-tools ", |m| &mut m.pin);
    let tail: Vec<_> = calls().into_iter().rev().take(2).rev().collect();
    assert_eq!(
        tail,
        [("tooling_pin".to_owned(), json!({"item": "platform-tools", "unpin": false})), ("tooling_policy".to_owned(), json!({})),],
        "a pin's answer lists only the pins: the report is read again"
    );
    assert!(info(&rt, "settings-pin-platform-tools").is_some());
    assert_eq!(model(&rt).pin.text, "", "the field empties");
    press_seen(&mut rt, "settings-unpin-platform-tools");
    assert!(info(&rt, "settings-pin-platform-tools").is_none());
    assert!(info(&rt, "settings-pins-none").is_some());
}

#[test]
fn the_api_page_says_where_the_api_is_served_or_why_not() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = demo_window();
    rt.update(|s, _| {
        s.socket = Some("/tmp/simee-desktop.sock".into());
        s.prefs.current.settings_page = "api".into();
    });
    cmd(&mut rt, ',');
    assert_eq!(info(&rt, "settings-api-state").and_then(|e| e.text).as_deref(), Some("On"));
    assert!(info(&rt, "settings-api-line").and_then(|e| e.text).is_some_and(|l| l.contains("/tmp/simee-desktop.sock")));
    rt.update(|s, _| {
        s.socket = None;
        s.socket_error = Some("the path is too long".into());
    });
    settle(&mut rt);
    assert_eq!(info(&rt, "settings-api-state").and_then(|e| e.text).as_deref(), Some("Off"), "facts follow the main window");
    assert!(info(&rt, "settings-api-line").and_then(|e| e.text).is_some_and(|l| l.contains("the path is too long")));
    assert!(info(&rt, "settings-file-line").and_then(|e| e.text).is_some_and(|l| l.contains("aren't saved")), "memory settings say so");
}

#[test]
fn a_changed_fact_doesnt_overwrite_what_is_being_typed() {
    let mut m = Model::new(Facts::default());
    let f = |dir: &str| Facts { settings: Settings { screenshot_dir: Some(dir.into()), ..Settings::default() }, ..Facts::default() };
    m.refresh(f("/a"));
    assert_eq!(m.shots.text, "/a");
    m.refresh(f("/b"));
    assert_eq!(m.shots.text, "/b", "untouched, it follows");
    m.shots = TextEdit::new("/typing");
    m.refresh(f("/c"));
    assert_eq!(m.shots.text, "/typing", "typed, it stays");
}

/// The native window's path: its pages edit its own model, its poll hands the edits to the main
/// window through the hub, and the main window's poll hands the facts back.
#[test]
fn the_native_window_and_the_main_window_trade_edits_and_facts() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut main = demo_window();
    let hub = main.state.settings_ui.hub.clone();
    let facts = super::facts(&main.state);
    let mut w = Window { hub: hub.clone(), model: Model::new(facts), inactive: false };
    w.model.policy = Policy::with_call(fake);
    let mut rt = Runtime::new(w, window_view, SIZE, Env::new(true, 2.0));
    rt.poll = Some(poll_window);
    rt.on_key = Some(window_key);
    rt.frame(0.0);
    // Open as `open` leaves it; a test can't open the native window itself.
    hub.borrow_mut().open = true;
    let (x, y) = rt.find("settings-sort-platform").expect("the sort");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(hub.borrow().changes, [Change::Sort("platform".into())], "the window's poll sent it");
    settle(&mut main);
    assert_eq!(main.state.prefs.current.device_sort, "platform", "the main window applied it");
    assert!(hub.borrow().changes.is_empty());
    assert!(hub.borrow().facts.as_ref().is_some_and(|f| f.settings.device_sort == "platform"), "and sent the facts back");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.model.facts.settings.device_sort, "platform");
    // A change that asks first asks in this window, and Run makes it.
    rt.update(|w, _| w.model.page = Page::Layout);
    rt.frame(1.0 / 60.0);
    rt.update(|w, _| w.model.press(Ask::Change(Change::ResetToolSections)));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (x, y) = rt.find("tool-confirm-yes").expect("the question, in the window");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.model.confirm.is_none());
    assert_eq!(std::mem::take(&mut hub.borrow_mut().changes), [Change::ResetToolSections]);
    // Closing it hands over what was still waiting and forgets the window.
    rt.update(|w, _| w.model.outbox.push(Change::ShowHiddenDevices));
    rt.update(on_window_close);
    assert!(!hub.borrow().open && !main.state.settings_ui.is_open());
    assert_eq!(hub.borrow().changes, [Change::ShowHiddenDevices]);
}

#[test]
fn the_new_settings_round_trip_and_an_older_file_has_their_defaults() {
    let old = crate::settings::parse(r#"{"version": 1, "last_device": "A"}"#).expect("an older file");
    assert_eq!((old.layout.as_str(), old.settings_page.as_str()), ("", ""));
    let s = Settings { layout: "tabs".into(), settings_page: "tooling".into(), ..Settings::default() };
    let text = serde_json::to_string(&s).expect("json");
    assert_eq!(crate::settings::parse(&text).expect("parses"), s);
}

#[test]
fn every_settings_scene_draws_the_window_on_its_page() {
    for (name, scene) in SCENES {
        let rt = window(scene);
        assert!(info(&rt, "settings-frame").is_some(), "{name}");
        let page = rt.state.settings_ui.inline.as_ref().expect(name).page;
        assert!(info(&rt, &format!("settings-page-{}", page.id())).is_some(), "{name}");
        // A key names one element: a group sharing its field's key takes the field's clicks.
        let mut keys: Vec<String> =
            rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.key).filter(|k| k.starts_with("settings-")).collect();
        keys.sort();
        let dupes: Vec<_> = keys.windows(2).filter(|w| w[0] == w[1]).map(|w| w[0].clone()).collect();
        assert!(dupes.is_empty(), "{name}: keys used twice: {dupes:?}");
    }
    let rt = window(android_scene);
    assert!(info(&rt, "settings-emu-ports-error").is_some(), "the Android scene shows a refused range");
    let rt = window(tooling_scene);
    assert!(info(&rt, "settings-pin-platform-tools").is_some(), "the Tooling scene lists its pins");
    let rt = window(network_scene);
    assert!(info(&rt, "settings-ca-device-android-pixel_9-state").is_some(), "the Network scene lists the devices given the CA");
}

/// #2017: the native window's frame per host. macOS and Linux keep the native title bar, so the
/// pages start at the window's top and the window is [`SIZE`]. Windows draws the title band: the
/// title at its left, ending before Rune's caption buttons, its blank part moving the window, and
/// the window that much taller so the pages keep their room.
#[test]
fn the_native_window_draws_a_title_band_on_windows_only() {
    use crate::host_terms::Host;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for h in [Host::Macos, Host::Linux, Host::Windows] {
        let _h = crate::shortcut_label::as_host(h);
        let w = Window { model: Model::new(super::facts(&demo_window().state)), ..Window::default() };
        let size = window_size(h);
        let mut rt = Runtime::new(w, window_view, size, Env::new(true, 2.0));
        rt.set_chrome_insets(crate::window_frame::insets_on(h));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let at = |rt: &Runtime<Window>, k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).map(|e| e.rect);
        let band = at(&rt, "settings-window-band");
        if h != Host::Windows {
            assert_eq!(size, SIZE, "{h:?}: the native title bar is outside the window's content");
            assert!(band.is_none(), "{h:?}: no band of its own");
            continue;
        }
        assert_eq!(size, (SIZE.0, SIZE.1 + crate::panes::title_h()));
        let band = band.expect("a title band on Windows");
        assert_eq!(band, [0.0, 0.0, SIZE.0, crate::panes::title_h()]);
        let title = at(&rt, "settings-window-title").expect("the title");
        assert!((title[0] - 16.0).abs() < 0.5 && title[0] + title[2] <= SIZE.0 - 138.0, "{title:?}");
        crate::panes::assert_top_area_moves_window(&mut rt, "settings-window-band");
    }
}

/// #2017: an inactive Settings window on Windows dims its title (and Rune's caption glyphs) to
/// `TextFillColorTertiary`, as Windows dims an inactive window's title bar, and gaining focus
/// brings the title's ink back; macOS and Linux keep the native title bar, which shows the state.
#[test]
fn an_inactive_settings_window_dims_its_title_on_windows() {
    use crate::host_terms::Host;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _h = crate::shortcut_label::as_host(Host::Windows);
    let w = Window { model: Model::new(super::facts(&demo_window().state)), ..Window::default() };
    let dark = w.model.facts.dark;
    let mut rt = Runtime::new(w, window_view, window_size(Host::Windows), Env::new(true, 2.0));
    rt.set_chrome_insets(crate::window_frame::insets_on(Host::Windows));
    let ink = |rt: &mut Runtime<Window>| {
        // Past the color's transition.
        for _ in 0..5 {
            rt.frame(0.5);
        }
        let all = rt.elements();
        let path = all.iter().find(|e| e.key.as_deref() == Some("settings-window-title")).map(|e| e.path.clone()).expect("the title");
        all.iter().find(|e| e.path.starts_with(&path) && e.text_color.is_some()).and_then(|e| e.text_color)
    };
    let active = ink(&mut rt);
    let dim = crate::host_look::neutrals::TEXT_TERTIARY.get(dark);
    assert_ne!(active, Some(dim));
    rt.update(|w, tx| on_window_focus(w, false, tx));
    assert_eq!(ink(&mut rt), Some(dim), "the title dims");
    rt.update(|w, tx| on_window_focus(w, true, tx));
    assert_eq!(ink(&mut rt), active, "and comes back");
}
