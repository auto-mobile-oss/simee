use super::*;

// Captured by the helper (crates/sim-coresim/native/axserver.m) on iPhone 17 simulators, 402 x 874
// points at 3x: Settings with its search field being edited and the keyboard up (iOS 27.2), Maps
// behind SpringBoard's location prompt (iOS 26.5), and Safari on example.com (iOS 27.2).
const KEYBOARD: &str = include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json");
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");
const WEB: &str = include_str!("../testdata/a11y-axserver-web-ios27.2.json");
// Safari's share sheet (#2838, iOS 27.2), portrait and turned to landscape right: its items are
// drawn by a view service (another process) and read in that view's own space, from its origin.
const SHARE: &str = include_str!("../testdata/a11y-axserver-share-ios27.2.json");
const SHARE_LANDSCAPE: &str = include_str!("../testdata/a11y-axserver-share-landscape-ios27.2.json");

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

fn observe(json: &str) -> Observation {
    match parse(json.as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(all(c));
    }
    out
}

fn labeled<'a>(w: &'a Window, label: &str) -> Option<&'a A11yNode> {
    all(&w.root).into_iter().find(|n| n.label.as_deref() == Some(label))
}

fn key(n: &A11yNode) -> &str {
    n.native["key"].as_str().expect("every node has a key")
}

#[test]
fn frames_round_trip_and_oversized_ones_are_refused() {
    let frame = encode_frame(b"{\"op\":\"ping\"}").expect("small");
    assert_eq!(&frame[..4], &[0, 0, 0, 13]);
    assert_eq!(frame_len([frame[0], frame[1], frame[2], frame[3]]), Ok(13));
    assert!(frame_len(((MAX_FRAME + 1) as u32).to_be_bytes()).is_err());
    assert!(encode_frame(&vec![0; MAX_FRAME + 1]).is_err());
}

#[test]
fn the_observe_request_names_springboard_and_the_wait() {
    let req: Value = serde_json::from_slice(&observe_request(Some((54830, "com.apple.springboard")), 5000)).expect("json");
    assert_eq!(req, json!({"op": "observe", "springboard": 54830, "springboard_bundle": "com.apple.springboard", "wait_ms": 5000}));
    let req: Value = serde_json::from_slice(&observe_request(None, DEFAULT_WAIT_MS)).expect("json");
    assert!(req.get("springboard").is_none());
    let ping: Value = serde_json::from_slice(&ping_request()).expect("json");
    assert_eq!(ping["op"], "ping");
}

#[test]
fn the_keyboard_is_its_own_window_in_the_app_and_the_edited_field_has_the_focus() {
    let o = observe(KEYBOARD);
    let settings: Vec<&Window> = o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some("com.apple.Preferences")).collect();
    let kinds: Vec<WindowKind> = settings.iter().map(|w| w.kind).collect();
    assert_eq!(kinds, [WindowKind::Application, WindowKind::Application, WindowKind::Keyboard]);
    let keyboard = settings[2];
    assert_eq!(keyboard.class.as_deref(), Some("UIRemoteKeyboardWindow"));
    let q = labeled(keyboard, "Q").expect("the Q key");
    assert_eq!(q.role, Role::Button);
    assert_eq!(q.actions, ["click"]);
    // SpringBoard's windows are the system's.
    assert!(o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some("com.apple.springboard")).all(|w| w.kind == WindowKind::System));

    let focus = o.focus.clone().expect("focus");
    let window = &o.windows[focus.window];
    assert!(window.focused);
    assert_eq!(o.windows.iter().filter(|w| w.focused).count(), 1);
    assert_eq!(window.bundle_id.as_deref(), Some("com.apple.Preferences"));
    let field = all(&window.root).into_iter().find(|n| Some(key(n)) == focus.key.as_deref()).expect("the focused node");
    assert_eq!((field.role, field.focused, field.value.as_deref()), (Role::TextField, Some(true), Some("")));
    // iOS 27.2 reads an empty field's placeholder out as its value: the recorded value is "Search".
    assert_eq!(field.native["placeholder"], "Search");
    assert_eq!(field.hint.as_deref(), Some("Search"));
    // [8, 500, 326, 28] points at 3x.
    assert_eq!(field.bounds, Some(Bounds { x: 24, y: 1500, width: 978, height: 84 }));
    assert!(o.errors.is_empty());
}

#[test]
fn springboards_alert_window_is_tagged_and_takes_the_focus() {
    let o = observe(ALERT);
    let alerts: Vec<(usize, &Window)> = o.windows.iter().enumerate().filter(|(_, w)| w.kind == WindowKind::Alert).collect();
    assert_eq!(alerts.len(), 1);
    let (i, alert) = alerts[0];
    assert_eq!((alert.class.as_deref(), alert.bundle_id.as_deref()), (Some("SBAlertItemWindow"), Some("com.apple.springboard")));
    assert_eq!(alert.bounds, Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }));
    assert!(labeled(alert, "Allow “Maps” to use your location?").is_some());
    let allow = labeled(alert, "Allow Once").expect("the button");
    assert_eq!((allow.role, allow.enabled), (Role::Button, Some(true)));
    assert_eq!(o.focus, Some(Focus { window: i, key: None }));
    // The app behind it is still read.
    assert!(o.windows.iter().any(|w| w.bundle_id.as_deref() == Some("com.apple.Maps") && w.kind == WindowKind::Application));
}

#[test]
fn a_web_views_content_hangs_under_its_host_with_the_web_content_pid() {
    let o = observe(WEB);
    let safari = o.windows.iter().find(|w| w.class.as_deref() == Some("MobileSafariWindow")).expect("Safari's window");
    // Safari's own tab title says it too; the page's is the one from another process.
    let page = all(&safari.root)
        .into_iter()
        .find(|n| n.label.as_deref() == Some("Example Domain") && n.native.contains_key("pid"))
        .expect("the page");
    let web_pid = page.native["pid"].as_i64().expect("a pid");
    assert_ne!(web_pid, i64::from(safari.pid));
    let link = labeled(safari, "Learn more").expect("the link");
    assert_eq!((link.role, link.native["pid"].as_i64()), (Role::Link, Some(web_pid)));
    let host =
        all(&safari.root).into_iter().find(|n| n.native.get("class").and_then(Value::as_str) == Some("AXRemoteElement")).expect("host");
    assert!(key(link).starts_with(key(host)), "{} under {}", key(link), key(host));
    // Nothing is being edited: the page marks its heading, paragraphs and links with native focus,
    // which isn't input focus. The focus is Safari's window, with no node.
    assert_eq!(o.focus.as_ref().map(|f| o.windows[f.window].class.as_deref()), Some(Some("MobileSafariWindow")));
    assert_eq!(o.focus.as_ref().and_then(|f| f.key.as_deref()), None);
    let web: Vec<_> = all(&safari.root).into_iter().filter(|n| n.native.get("pid").and_then(Value::as_i64) == Some(web_pid)).collect();
    assert!(web.iter().any(|n| n.native.get("native_focus") == Some(&json!(true))), "native focus is kept as a native field");
    assert!(web.iter().all(|n| n.focused != Some(true)), "no web node has input focus");
}

#[test]
fn a_web_text_field_with_native_focus_is_not_input_focus() {
    // The web fixture's "Learn more" link, turned into a text field that keeps the page's native focus
    // and has no editing trait: a form on a page where nothing is being edited.
    fn retype(v: &mut Value) -> bool {
        if v.get("label") == Some(&json!("Learn more")) {
            assert_eq!(v["native_focus"], json!(true));
            v["type"] = json!(kind::TEXT_FIELD);
            v["label"] = json!("Email");
            return true;
        }
        match v {
            Value::Object(m) => m.values_mut().any(retype),
            Value::Array(a) => a.iter_mut().any(retype),
            _ => false,
        }
    }
    let mut fixture: Value = serde_json::from_str(WEB).expect("json");
    assert!(retype(&mut fixture), "the link in the fixture");
    let json = fixture.to_string();
    let o = observe(&json);
    let safari = o.windows.iter().find(|w| w.class.as_deref() == Some("MobileSafariWindow")).expect("Safari's window");
    let f = labeled(safari, "Email").expect("the field");
    assert_eq!((f.role, f.focused), (Role::TextField, Some(false)));
    assert_eq!(o.focus.as_ref().and_then(|f| f.key.as_deref()), None);
}

#[test]
fn a_window_that_reports_pixels_is_not_scaled_again() {
    let o = observe(WEB);
    let root = o.windows.iter().find(|w| w.class.as_deref() == Some("UIRootSceneWindow")).expect("root scene window");
    assert_eq!(root.bounds, Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }));
    let status = o.windows.iter().find(|w| w.class.as_deref() == Some("SBStatusBarWindow")).expect("status bar window");
    assert_eq!(status.bounds, Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }));
}

#[test]
fn a_window_reports_pixels_by_its_frame_alone_whatever_its_class() {
    // The status bar window above is 402 x 874 points, ordinary 3x scaling, so only the root scene
    // window there needs the heuristic. Here the frame decides: windows of one class whose frames
    // are the whole screen in pixels (either orientation) are not scaled again, a window that is
    // merely screen-sized in points is, and so is one a pixel off the screen's size.
    let window = |frame: [f64; 4]| json!({"class": "UIWindow", "type": 2, "frame": frame, "children": [{"class": "UIView", "frame": [10.0, 20.0, 30.0, 40.0]}]});
    let json = json!({"t": "observe", "v": 1, "processes": [{"pid": 7, "bundle": "a.b", "role": "app", "tree": {
    "class": "App", "type": 1, "children": [
        window([0.0, 0.0, 1206.0, 2622.0]),
        window([0.0, 0.0, 2622.0, 1206.0]),
        window([0.0, 0.0, 402.0, 874.0]),
        window([0.0, 0.0, 1206.0, 2300.0]),
    ]}}]});
    let o = match parse(json.to_string().as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => unreachable!(),
    };
    let sizes: Vec<(i32, i32)> = o.windows.iter().map(|w| w.bounds.map(|b| (b.width, b.height)).expect("bounds")).collect();
    assert_eq!(sizes, [(1206, 2622), (2622, 1206), (1206, 2622), (3618, 6900)]);
    // The nodes inside follow their window's scale: 1 in a pixel window, 3 in the others.
    let child: Vec<Bounds> = o.windows.iter().map(|w| w.root.children[0].bounds.expect("bounds")).collect();
    assert_eq!(child[0], Bounds { x: 10, y: 20, width: 30, height: 40 });
    assert_eq!(child[1], child[0]);
    assert_eq!(child[2], Bounds { x: 30, y: 60, width: 90, height: 120 });
    assert_eq!(child[3], child[2]);
}

#[test]
fn edges_round_half_away_from_zero() {
    let json = json!({"t": "observe", "v": 1, "processes": [{"pid": 7, "bundle": "a.b", "role": "app", "tree": {
    "class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0, 0, 402, 874], "children": [
        {"class": "UIView", "frame": [-0.5, 0.5, 1.0, 1.0]},
        {"class": "UIView", "frame": [1.5, -1.5, 1.0, 1.0]},
    ]}]}}]});
    let o = match parse(json.to_string().as_bytes(), Screen { scale: 1.0, width_px: 402, height_px: 874 }).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => unreachable!(),
    };
    let kids: Vec<Option<Bounds>> = o.windows[0].root.children.iter().map(|n| n.bounds).collect();
    // -0.5 -> -1, 0.5 -> 1, 1.5 -> 2, -1.5 -> -2, -0.5 -> -1 (right of the second: 2.5 -> 3).
    assert_eq!(kids, [Some(Bounds::from_corners(-1, 1, 1, 2)), Some(Bounds::from_corners(2, -2, 3, -1))]);
}

#[test]
fn keys_are_structural_and_ignore_ax_identity() {
    let tree = |ids: [&str; 3]| {
        json!({"t": "observe", "v": 1, "processes": [{"pid": 7, "bundle": "a.b", "role": "app", "tree": {
        "class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "ax": ids[0], "children": [
            {"class": "B", "type": 9, "identifier": "save", "ax": ids[1]},
            {"class": "B", "type": 9, "identifier": "dup", "ax": ids[2]},
            {"class": "B", "type": 9, "identifier": "dup"},
            {"class": "T", "type": 48, "label": "a/b"},
        ]}]}}]})
        .to_string()
    };
    let keys = |json: String| -> Vec<String> {
        let Reply::Observation(o) = parse(json.as_bytes(), IPHONE_17).expect("parses") else { unreachable!() };
        all(&o.windows[0].root).into_iter().map(|n| key(n).to_string()).collect()
    };
    let first = keys(tree(["{pid=7} {uid=[ID:1 hash:0x1]}", "{pid=7} {uid=[ID:2 hash:0x2]}", "x"]));
    assert_eq!(
        first,
        [
            "a.b/UIWindow[0]",
            "a.b/UIWindow[0]/button#save",
            "a.b/UIWindow[0]/button[1]",
            "a.b/UIWindow[0]/button[2]",
            "a.b/UIWindow[0]/text[0]"
        ]
    );
    // A rebuilt element (a new AX identity) keeps its key.
    assert_eq!(keys(tree(["{pid=7} {uid=[ID:9 hash:0x9]}", "{pid=7} {uid=[ID:8 hash:0x8]}", "y"])), first);
}

#[test]
fn every_node_of_a_capture_has_a_key_unique_in_its_window() {
    for json in [KEYBOARD, ALERT, WEB] {
        let o = observe(json);
        let mut window_keys = std::collections::HashSet::new();
        for w in &o.windows {
            assert!(window_keys.insert(key(&w.root).to_string()), "window key {}", key(&w.root));
            let mut seen = std::collections::HashSet::new();
            for n in all(&w.root) {
                assert!(seen.insert(key(n)), "duplicate key {}", key(n));
                assert!(n.native.contains_key("ax_id"));
            }
        }
    }
}

#[test]
fn roles_follow_the_automation_type_then_the_traits() {
    use trait_bit as t;
    assert_eq!(role_for(Some(9), 0), Role::Button);
    assert_eq!(role_for(Some(45), 0), Role::TextField);
    assert_eq!(role_for(Some(58), 0), Role::Web);
    assert_eq!(role_for(Some(44), 0), Role::Button);
    assert_eq!(role_for(Some(0), t::BUTTON | t::STATIC_TEXT), Role::Button);
    assert_eq!(role_for(Some(0), t::STATIC_TEXT | t::HEADER), Role::Heading);
    assert_eq!(role_for(Some(48), t::HEADER), Role::Heading);
    assert_eq!(role_for(None, t::ADJUSTABLE), Role::Slider);
    assert_eq!(role_for(None, 1 << 33), Role::Group);
}

#[test]
fn a_failed_process_is_an_error_beside_the_others() {
    let json = json!({"t": "observe", "v": 1, "enabled_app_accessibility": true, "ms": 12.5, "processes": [
        {"pid": 7, "bundle": "a.b", "role": "app", "error": "com.apple.dt.xctest.automation-support.error 5 (AX -25215)"},
        {"pid": 8, "role": "springboard", "tree": {"class": "SpringBoard", "type": 1, "children": [{"class": "SBWindow", "type": 2}]}},
    ]});
    let Reply::Observation(o) = parse(json.to_string().as_bytes(), IPHONE_17).expect("parses") else { unreachable!() };
    assert_eq!(
        o.errors,
        [ProcessError {
            pid: 7,
            bundle_id: Some("a.b".into()),
            error: "com.apple.dt.xctest.automation-support.error 5 (AX -25215)".into()
        }]
    );
    assert_eq!((o.windows.len(), o.windows[0].kind, o.focus.clone()), (1, WindowKind::System, None));
    assert_eq!(key(&o.windows[0].root), "pid8/SBWindow[0]");
    assert!(o.enabled_app_accessibility);
}

#[test]
fn pong_error_and_unknown_answers() {
    assert_eq!(parse(br#"{"t":"pong"}"#, IPHONE_17), Ok(Reply::Pong));
    let err = parse(br#"{"t":"error","code":"bad_request","message":"unknown op"}"#, IPHONE_17).expect_err("error");
    assert!(err.contains("bad_request") && err.contains("unknown op"), "{err}");
    assert!(parse(br#"{"t":"observe","v":2,"processes":[]}"#, IPHONE_17).expect_err("v2").contains("version 2"));
    assert!(parse(br#"{"t":"later"}"#, IPHONE_17).is_err());
    assert!(parse(b"not json", IPHONE_17).is_err());
}

#[test]
fn an_observation_says_whether_automation_mode_was_on() {
    let with = |automation: Value| {
        let mut answer = json!({"t": "observe", "v": 1, "ms": 1.0, "processes": []});
        if !automation.is_null() {
            answer["automation"] = automation;
        }
        observe(&answer.to_string()).automation
    };
    assert_eq!(with(json!(true)), Some(true));
    assert_eq!(with(json!(false)), Some(false));
    // A helper from before #2120 doesn't say; the captured fixtures are from one.
    assert_eq!(with(Value::Null), None);
    assert_eq!(observe(KEYBOARD).automation, None);
}

#[test]
fn an_observation_says_whether_voiceover_was_switched_on() {
    let with = |v: Value| observe(&json!({"t": "observe", "v": 1, "processes": [], "voiceover": v}).to_string()).voiceover;
    assert_eq!((with(json!(true)), with(json!(false)), with(Value::Null)), (Some(true), Some(false), None));
}

/// A read of SpringBoard (pid 1) and the apps `apps` (pid, bundle), in that order, one window each.
fn apps_on_screen(apps: &[(i32, &str)]) -> Observation {
    let window = |label: &str| {
        format!(
            r#"{{"class":"App","type":1,"children":[{{"class":"UIWindow","type":2,"frame":[0,0,402,874],"children":[{{"class":"B","type":9,"label":"{label}","frame":[10,20,30,40]}}]}}]}}"#
        )
    };
    let mut processes = vec![format!(r#"{{"pid":1,"bundle":"com.apple.springboard","role":"springboard","tree":{}}}"#, window("home"))];
    for (pid, bundle) in apps {
        processes.push(format!(r#"{{"pid":{pid},"bundle":"{bundle}","role":"app","tree":{}}}"#, window(bundle)));
    }
    observe(&format!(r#"{{"t":"observe","v":1,"ms":1,"processes":[{}]}}"#, processes.join(",")))
}

fn pids(o: &Observation) -> Vec<i32> {
    o.windows.iter().map(|w| w.pid).collect()
}

#[test]
fn the_app_that_came_on_screen_last_is_in_front_and_has_the_focus() {
    let mut order = AppOrder::default();
    let mut one = apps_on_screen(&[(10, "a.settings")]);
    order.apply(&mut one, 0);
    assert_eq!(pids(&one), [1, 10]);
    // Safari comes on screen while Settings is still there (an app switch), listed after it.
    let mut both = apps_on_screen(&[(10, "a.settings"), (11, "a.safari")]);
    order.apply(&mut both, 0);
    assert_eq!(pids(&both), [1, 11, 10], "SpringBoard keeps its place; Safari is in front");
    let focus = both.focus.as_ref().expect("focus");
    assert_eq!(both.windows[focus.window].pid, 11, "the frontmost app's window has the focus");
    assert!(both.windows[focus.window].focused && !both.windows[2].focused);
    // Listed the other way around next time, the order holds.
    let mut again = apps_on_screen(&[(11, "a.safari"), (10, "a.settings")]);
    order.apply(&mut again, 0);
    assert_eq!(pids(&again), [1, 11, 10]);
    // Settings leaves the screen, then comes back: it is the newest again.
    let mut alone = apps_on_screen(&[(11, "a.safari")]);
    order.apply(&mut alone, 0);
    let mut back = apps_on_screen(&[(11, "a.safari"), (10, "a.settings")]);
    order.apply(&mut back, 0);
    assert_eq!(pids(&back), [1, 10, 11]);
}

#[test]
fn an_app_just_launched_is_in_front_until_a_read_shows_it() {
    // Neither app was read before (#4849): the order they are listed in doesn't say which is new.
    let both = || apps_on_screen(&[(10, "a.settings"), (11, "a.safari")]);
    let mut order = AppOrder::default();
    order.launched(11);
    let mut first = both();
    order.apply(&mut first, 0);
    assert_eq!(pids(&first), [1, 11, 10]);
    let mut again = both();
    order.apply(&mut again, 0);
    assert_eq!(pids(&again), [1, 11, 10], "and stays there");
    // An app that was already running and on screen is brought in front too.
    order.launched(10);
    let mut back = both();
    order.apply(&mut back, 0);
    assert_eq!(pids(&back), [1, 10, 11]);
}

#[test]
fn without_history_the_helpers_order_stands() {
    let mut o = apps_on_screen(&[(10, "a.settings"), (11, "a.safari")]);
    let before = o.clone();
    AppOrder::default().apply(&mut o, 0);
    assert_eq!(o, before);
}

/// One process's entry in a read: `windows` are its windows' classes, each with one button.
fn process(pid: i32, bundle: &str, role: &str, windows: &[&str]) -> String {
    let windows: Vec<String> = windows
        .iter()
        .map(|class| {
            let child = match *class {
                "UIRemoteKeyboardWindow" => r#"{"class":"UIKeyboard","type":19,"frame":[0,500,402,374]}"#.to_string(),
                "_UIAlertControllerShimPresenterWindow" => {
                    r#"{"class":"_UIAlertControllerView","type":7,"frame":[50,300,302,200]}"#.to_string()
                }
                _ => format!(r#"{{"class":"B","type":9,"label":"{bundle}","frame":[10,20,30,40]}}"#),
            };
            format!(r#"{{"class":"{class}","type":2,"frame":[0,0,402,874],"children":[{child}]}}"#)
        })
        .collect();
    format!(r#"{{"pid":{pid},"bundle":"{bundle}","role":"{role}","tree":{{"class":"App","type":1,"children":[{}]}}}}"#, windows.join(","))
}

fn read(processes: &[String]) -> Observation {
    observe(&format!(r#"{{"t":"observe","v":1,"ms":1,"processes":[{}]}}"#, processes.join(",")))
}

const WIDGETS: &str = "com.apple.chrono.WidgetRenderer-Default";

#[test]
fn the_widget_renderer_is_springboards_and_springboard_has_the_focus_on_the_home_screen() {
    // The home screen on iOS 27.2: SpringBoard, then the widget renderer RunningBoard lists as an
    // app on screen (#2218), its windows first in SpringBoard's.
    assert!(springboard_hosted(WIDGETS));
    assert!(!springboard_hosted("com.apple.Preferences"));
    // The iPad Dock's folder service (#3993) is SpringBoard's; Files, which it opens, is an app.
    assert!(springboard_hosted("com.apple.DocumentManager.DockFolderViewService"));
    assert!(!springboard_hosted("com.apple.DocumentsApp"));
    let sb = process(1, "com.apple.springboard", "springboard", &["SBHomeScreenWindow", "SBStatusBarWindow"]);
    let widgets = process(5, WIDGETS, "app", &["WidgetRenderer.WidgetWindow", "WidgetRenderer.WidgetWindow"]);
    let mut o = read(&[sb.clone(), widgets.clone()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(o.windows.iter().all(|w| w.kind == WindowKind::System), "{:?}", o.windows.iter().map(|w| w.kind).collect::<Vec<_>>());
    let focus = o.focus.clone().expect("focus");
    assert_eq!((o.windows[focus.window].pid, o.windows[focus.window].class.as_deref()), (1, Some("SBHomeScreenWindow")));
    assert_eq!(o.windows.iter().filter(|w| w.focused).count(), 1);
    // An app in front of the home screen still takes the focus (`sim-core`'s `foreground` tests
    // check the front app over the same windows).
    let mut o = read(&[sb, widgets, process(10, "a.settings", "app", &["UIWindow"])]);
    AppOrder::default().apply(&mut o, 0);
    let focus = o.focus.clone().expect("focus");
    assert_eq!(o.windows[focus.window].pid, 10);
}

#[test]
fn an_apps_alert_and_keyboard_windows_move_with_it() {
    let sb = || process(1, "com.apple.springboard", "springboard", &["SBHomeScreenWindow"]);
    let settings = || process(10, "a.settings", "app", &["UIWindow", "UIRemoteKeyboardWindow"]);
    let maps = || process(11, "a.maps", "app", &["UIWindow", "_UIAlertControllerShimPresenterWindow"]);
    let mut order = AppOrder::default();
    let mut one = read(&[sb(), settings()]);
    order.apply(&mut one, 0);
    // Maps comes on screen last, listed first: it and its alert go in front of Settings and its
    // keyboard, each process's windows in their own order.
    let mut both = read(&[sb(), maps(), settings()]);
    order.apply(&mut both, 0);
    let both_kinds: Vec<(i32, WindowKind)> = both.windows.iter().map(|w| (w.pid, w.kind)).collect();
    assert_eq!(
        both_kinds,
        [
            (1, WindowKind::System),
            (11, WindowKind::Application),
            (11, WindowKind::Alert),
            (10, WindowKind::Application),
            (10, WindowKind::Keyboard)
        ]
    );
    let mut swapped = read(&[sb(), settings(), maps()]);
    order.apply(&mut swapped, 0);
    assert_eq!(pids(&swapped), [1, 11, 11, 10, 10], "listed the other way around, the order holds");
    let focus = swapped.focus.as_ref().expect("focus");
    assert_eq!((swapped.windows[focus.window].pid, swapped.windows[focus.window].kind), (11, WindowKind::Alert));
}

#[test]
fn an_app_whose_read_failed_keeps_its_rank() {
    let sb = || process(1, "com.apple.springboard", "springboard", &["SBHomeScreenWindow"]);
    let left = || process(10, "a.notes", "app", &["UIWindow"]);
    let right = || process(11, "a.safari", "app", &["UIWindow"]);
    let failed = r#"{"pid":10,"bundle":"a.notes","role":"app","error":"AX -25204"}"#.to_string();
    // Split view: Safari came on screen last, so it is in front.
    let mut order = AppOrder::default();
    order.apply(&mut read(&[sb(), left()]), 0);
    let mut both = read(&[sb(), left(), right()]);
    order.apply(&mut both, 0);
    assert_eq!(pids(&both), [1, 11, 10]);
    // Notes' read fails once (a one-shot observe leaves its windows out); Safari stays in front.
    let mut once = read(&[sb(), failed, right()]);
    order.apply(&mut once, 0);
    assert_eq!(pids(&once), [1, 11]);
    assert_eq!(once.errors.iter().map(|e| e.pid).collect::<Vec<_>>(), [10]);
    // Back at the next read, Notes isn't new: it keeps its rank behind Safari and the focus stays.
    let mut back = read(&[sb(), left(), right()]);
    order.apply(&mut back, 0);
    assert_eq!(pids(&back), [1, 11, 10]);
    assert_eq!(back.windows[back.focus.as_ref().expect("focus").window].pid, 11);
    // An app that left the screen (neither read nor failed) is forgotten, and new when it returns.
    order.apply(&mut read(&[sb(), right()]), 0);
    let mut returned = read(&[sb(), right(), left()]);
    order.apply(&mut returned, 0);
    assert_eq!(pids(&returned), [1, 10, 11]);
}

#[test]
fn a_defaults_request_carries_the_arguments_as_given() {
    let args: Vec<String> = ["write", "-g", "AppleLanguages", "-array", "en-US", "fr \"x\""].iter().map(|s| (*s).to_owned()).collect();
    let body: serde_json::Value = serde_json::from_slice(&defaults_request(&args)).expect("json");
    assert_eq!(body["op"], "defaults");
    assert_eq!(body["argv"], serde_json::json!(args));
}

#[test]
fn a_defaults_answer_is_what_was_printed_or_left_to_the_stock_tool() {
    assert_eq!(
        parse_defaults(br#"{"t":"defaults","out":"(\n    en,\n    fr\n)\n","err":""}"#).expect("printed"),
        Defaults::Printed { out: "(\n    en,\n    fr\n)\n".into(), err: String::new() }
    );
    assert_eq!(
        parse_defaults(br#"{"t":"defaults","stock":true,"why":"an empty domain"}"#).expect("stock"),
        Defaults::Stock("an empty domain".into())
    );
    // An older helper that doesn't know the op refuses it.
    let e = parse_defaults(br#"{"t":"error","code":"bad_request","message":"unknown op"}"#).expect_err("refused");
    assert!(e.contains("bad_request") && e.contains("unknown op"), "{e}");
    assert!(parse_defaults(br#"{"t":"pong"}"#).is_err());
    assert!(parse_defaults(b"not json").is_err());
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_helper_answers_the_plain_forms_simee_runs() {
    for a in [
        &["read", "-g", "AppleLanguages"][..],
        &["read", "NSGlobalDomain"],
        &["read", "com.apple.Accessibility", "InvertColorsEnabled"],
        &["delete", "-globalDomain", "AppleLocale"],
        &["write", "-g", "AppleLocale", "-string", "fr_FR"],
        &["write", "d", "k", "-int", "42"],
        &["write", "d", "k", "-float", "0.5"],
        &["write", "d", "k", "-bool", "TRUE"],
        &["write", "d", "k", "-boolean", "no"],
        &["write", "-g", "AppleLanguages", "-array", "fr-FR", "en-US"],
        &["write", "-g", "AppleKeyboards", "-array", "de_DE@sw=QWERTZ-German;hw=German", "x y", "a=b", "1", ""],
    ] {
        assert_eq!(defaults_left_to_stock(&argv(a)), None, "{a:?}");
    }
}

#[test]
fn an_array_element_stock_defaults_would_parse_as_a_plist_goes_to_it() {
    // Stock `defaults` reads each -array element as a plist value: `(a)` is an array, `{x=1;}` a
    // dictionary, `<integer>1</integer>` a number, `<abcd>` data, `"en"` the string en, and a
    // leading space is skipped before it parses. The helper would store each as a string.
    for e in ["(a)", "{x=1;}", "<integer>1</integer>", "<abcd>", "\"en\"", " (a)", "\ten", "-x"] {
        let a = argv(&["write", "-g", "AppleKeyboards", "-array", "en_US@hw=US", e]);
        assert!(defaults_left_to_stock(&a).is_some(), "{e:?}");
    }
}

#[test]
fn a_bool_stock_defaults_refuses_goes_to_it() {
    // Stock `defaults` takes yes, no, true and false in any case, and refuses 1, 0 and the rest
    // with its usage text, writing nothing: the helper must not write them.
    for v in ["1", "0", "y", "n", "on", "off", " yes", "yes ", "2", ""] {
        assert!(defaults_left_to_stock(&argv(&["write", "d", "k", "-bool", v])).is_some(), "{v:?}");
    }
    for v in ["YES", "Yes", "no", "TRUE", "true", "False"] {
        assert_eq!(defaults_left_to_stock(&argv(&["write", "d", "k", "-bool", v])), None, "{v:?}");
    }
}

#[test]
fn other_forms_and_domains_go_to_stock_defaults() {
    for a in [
        &["read"][..],
        &["read", "d", "k", "extra"],
        &["read", "-currentHost", "d"],
        &["read", "/tmp/x.plist"],
        &["read", "~/x"],
        &["read", ""],
        &["delete", "d"],
        &["write", "d", "k"],
        &["write", "d", "k", "-dict", "a", "b"],
        &["write", "d", "k", "-array-add", "a"],
        &["write", "d", "k", "-string", "a", "b"],
        &["write", "d", "k", "v"],
        &["import", "d", "f"],
        &["domains", "x"],
    ] {
        assert!(defaults_left_to_stock(&argv(a)).is_some(), "{a:?}");
    }
}

#[test]
fn only_a_read_the_helper_didnt_answer_goes_on_to_stock_defaults() {
    // A write or delete that went out may still land after the stock tool's: no fallback then.
    assert_eq!(after_unanswered(&argv(&["read", "d", "k"])), Fallback::Stock);
    assert_eq!(after_unanswered(&argv(&["read", "d"])), Fallback::Stock);
    assert_eq!(after_unanswered(&argv(&["write", "d", "k", "-string", "v"])), Fallback::Fail);
    assert_eq!(after_unanswered(&argv(&["delete", "d", "k"])), Fallback::Fail);
}

/// The share sheet's host (the `AXRemoteElement` its view service draws in) in Safari's window.
fn share_host(o: &Observation) -> (&Window, &A11yNode) {
    o.windows
        .iter()
        .find_map(|w| all(&w.root).into_iter().find(|n| n.native.get("remote_offset").is_some_and(|v| v != &json!([0, 0]))).map(|n| (w, n)))
        .expect("the share sheet's host")
}

#[test]
fn a_share_sheets_items_are_placed_where_the_sheet_shows() {
    // The sheet shows at the bottom of the screen, at (27, 1441) pixels; its service puts its items
    // from its own origin (News at 59, 387 pixels there).
    let o = observe(SHARE);
    let (safari, host) = share_host(&o);
    assert_eq!(host.bounds, Some(Bounds { x: 27, y: 1441, width: 1152, height: 1154 }));
    assert_eq!(host.native["remote_offset"], json!([27, 1441]));
    let news = all(&safari.root).into_iter().find(|n| n.label.as_deref() == Some("News") && n.role == Role::ListItem).expect("News");
    assert_eq!(news.bounds, Some(Bounds { x: 86, y: 1828, width: 246, height: 361 }));
    assert_eq!(news.native.get("remote_view"), Some(&json!(true)));
    // The service's root view spans the sheet, and every item of it is inside the sheet.
    let toolbar = labeled(safari, "Toolbar").expect("the service's toolbar");
    assert_eq!(toolbar.bounds, host.bounds);
    let sheet = host.bounds.expect("bounds");
    for n in all(host).into_iter().skip(1) {
        assert_eq!(n.native.get("remote_view"), Some(&json!(true)), "{}", key(n));
        if let Some(b) = n.bounds.filter(|b| b.width > 0 && b.height > 0) {
            assert!(b.x >= sheet.x && b.y >= sheet.y && b.x + b.width <= sheet.x + sheet.width, "{} at {b:?} outside {sheet:?}", key(n));
        }
    }
    // The host itself is Safari's, not the service's.
    assert_eq!(host.native.get("remote_view"), None);
}

#[test]
fn a_share_sheet_in_landscape_is_placed_in_the_turned_interfaces_space() {
    // Landscape right: the window is 874 x 402 points and the sheet shows from x 87 points; the
    // helper's frames are already in the interface's space, so only the host's offset applies.
    let o = observe(SHARE_LANDSCAPE);
    let (safari, host) = share_host(&o);
    assert_eq!(safari.bounds, Some(Bounds { x: 0, y: 0, width: 2622, height: 1206 }));
    assert_eq!(host.bounds, Some(Bounds { x: 261, y: 3, width: 2098, height: 1203 }));
    assert_eq!(host.native["remote_offset"], json!([261, 3]));
    let news = all(&safari.root).into_iter().find(|n| n.label.as_deref() == Some("News") && n.role == Role::ListItem).expect("News");
    assert_eq!(news.bounds, Some(Bounds { x: 380, y: 449, width: 246, height: 361 }));
}

#[test]
fn web_content_shares_its_hosts_space_and_stays_put() {
    // The web view's own frame in WebContent is the host's, so its page doesn't move; it is still
    // content another process draws.
    let o = observe(SHARE);
    let safari = o.windows.iter().find(|w| w.class.as_deref() == Some("MobileSafariWindow")).expect("Safari's window");
    let web_host =
        all(&safari.root).into_iter().find(|n| n.native.get("remote_offset") == Some(&json!([0, 0]))).expect("the web view's host");
    let link = all(web_host).into_iter().find(|n| n.label.as_deref() == Some("Learn more")).expect("the link");
    assert_eq!(link.native.get("remote_view"), Some(&json!(true)));
    assert_eq!(link.bounds.map(|b| (b.x, b.width, b.height)), Some((480, 246, 63)));
}

#[test]
fn a_remote_view_in_a_remote_view_moves_by_both_and_an_older_helpers_answer_by_neither() {
    // Outer host at (10, 20) points, its service's root at its own origin; in it, an inner host at
    // (5, 5) whose own process puts its root at (100, 100) and a leaf there.
    let leaf = json!({"class": "UIView", "label": "leaf", "frame": [100.0, 100.0, 2.0, 2.0]});
    let inner = json!({"class": "AXRemoteElement", "pid": 3, "frame": [5.0, 5.0, 2.0, 2.0], "remote_frame": [100.0, 100.0, 2.0, 2.0], "children": [leaf]});
    let outer = json!({"class": "AXRemoteElement", "pid": 2, "frame": [10.0, 20.0, 50.0, 50.0], "remote_frame": [0.0, 0.0, 50.0, 50.0], "children": [inner]});
    let answer = |host: Value| {
        json!({"t": "observe", "v": 1, "processes": [{"pid": 1, "bundle": "a.b", "role": "app", "tree": {
            "class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0.0, 0.0, 402.0, 874.0], "children": [host]}]}}]})
    };
    let read = |v: Value| match parse(v.to_string().as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => unreachable!(),
    };
    let o = read(answer(outer.clone()));
    let leaf_of = |o: &Observation| labeled(&o.windows[0], "leaf").and_then(|n| n.bounds);
    // (100, 100) + (15 - 100, 25 - 100) = (15, 25) points: on the inner host, at 3x.
    assert_eq!(leaf_of(&o), Some(Bounds { x: 45, y: 75, width: 6, height: 6 }));
    let inner_host = &o.windows[0].root.children[0].children[0];
    assert_eq!((inner_host.bounds.map(|b| (b.x, b.y)), &inner_host.native["remote_offset"]), (Some((45, 75)), &json!([-255, -225])));
    // An answer without `remote_frame` (a helper before #2838) is read as it was.
    let mut old = outer;
    old.as_object_mut().expect("object").remove("remote_frame");
    old["children"][0].as_object_mut().expect("object").remove("remote_frame");
    let o = read(answer(old));
    assert_eq!(leaf_of(&o), Some(Bounds { x: 300, y: 300, width: 6, height: 6 }));
    assert!(all(&o.windows[0].root).iter().all(|n| !n.native.contains_key("remote_offset") && !n.native.contains_key("remote_view")));
}

// A sample app's ASWebAuthenticationSession and SFSafariViewController on a local sign-in page
// (#3049, iOS 27.2). SafariViewService draws both: its own window is read, and the app's window
// hangs the same tree under the scene it hosts. Its web content is WebContent's.
const WEB_AUTH: &str = include_str!("../testdata/a11y-axserver-webauth-ios27.2.json");
const SAFARI_VC: &str = include_str!("../testdata/a11y-axserver-safarivc-ios27.2.json");

/// The sign-in page's username field in each window that shows it, by app.
fn username_fields(o: &Observation) -> Vec<(&str, Bounds)> {
    o.windows
        .iter()
        .flat_map(|w| {
            all(&w.root)
                .into_iter()
                .filter(|n| n.role == Role::TextField && n.label.as_deref() == Some("Username"))
                .filter_map(move |n| Some((w.bundle_id.as_deref()?, n.bounds?)))
        })
        .collect()
}

#[test]
fn web_content_in_a_sheet_stays_where_its_page_puts_it() {
    // The auth sheet shows from 62 points down; WebContent gives its own root at (0, 0) but its
    // page's elements already in the window's space: the field is at 232 points (696 pixels) on
    // screen. Moving it by the host's 62 points put it at 882, and a tap there missed it.
    let o = observe(WEB_AUTH);
    let fields = username_fields(&o);
    assert_eq!(fields.len(), 2, "{fields:?}");
    for (app, b) in fields {
        assert_eq!((b.x, b.y, b.width, b.height), (24, 696, 969, 132), "{app}");
    }
    // The web view's host moved nothing; it is still content another process draws.
    let service = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("com.apple.SafariViewService")).expect("the service");
    let host = all(&service.root).into_iter().find(|n| n.native.contains_key("remote_offset")).expect("the web content's host");
    assert_eq!(host.native["remote_offset"], json!([0, 0]));
    let sign_in = all(host).into_iter().find(|n| n.label.as_deref() == Some("Sign in") && n.role == Role::Button).expect("Sign in");
    assert_eq!(sign_in.native.get("remote_view"), Some(&json!(true)));
    assert_eq!(sign_in.bounds.map(|b| b.y), Some(825));
    // The page's own root is in WebContent's (0, 0) space like any remote root: it shows where its
    // host does, 62 points (186 pixels) down, while its elements keep their window positions.
    let page =
        all(host).into_iter().find(|n| n.native.get("class") == Some(&json!("WKAccessibilityWebPageObject"))).expect("the page root");
    assert_eq!(page.bounds.map(|b| b.y), host.bounds.map(|b| b.y));
    assert_eq!(page.bounds.map(|b| b.y), Some(186));
}

#[test]
fn a_full_screen_safari_view_controllers_page_is_where_it_shows() {
    // SFSafariViewController covers the screen: its field is at 216 points in both windows.
    let o = observe(SAFARI_VC);
    let fields = username_fields(&o);
    assert_eq!(fields.len(), 2, "{fields:?}");
    for (app, b) in fields {
        assert_eq!((b.x, b.y, b.width, b.height), (24, 648, 969, 132), "{app}");
    }
}

#[test]
fn a_hosted_view_services_host_names_the_service() {
    // The app's window hangs SafariViewService's tree under the scene it hosts: that host names
    // the process that draws it, by the bundle id of its window in the same answer.
    let o = observe(WEB_AUTH);
    let app = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("dev.simee.remoteprobe")).expect("the app");
    let hosts: Vec<_> = all(&app.root).into_iter().filter(|n| n.native.contains_key("remote_app")).collect();
    assert!(!hosts.is_empty());
    for h in &hosts {
        assert_eq!(h.native["remote_app"], json!("com.apple.SafariViewService"), "{}", key(h));
        assert!(h.native.contains_key("remote_offset"), "{}", key(h));
    }
    // WebContent has no window of its own in the answer: its host carries only its pid.
    let web_host = all(&app.root)
        .into_iter()
        .find(|n| {
            n.native.contains_key("remote_offset")
                && n.children.iter().any(|c| c.native.get("class") == Some(&json!("WKAccessibilityWebPageObject")))
        })
        .expect("the web content's host");
    assert_eq!(web_host.native.get("remote_app"), None);
    assert!(web_host.native.contains_key("pid"));
    // The app's own nodes aren't labeled.
    assert_eq!(app.root.native.get("remote_app"), None);
}

// Settings' Privacy & Security on iOS 27.2 (#2431): the header's "Learn more…" is a SwiftUI
// `LinkElement` child of the header's text, with no range of its own.
const LINKS: &str = include_str!("../testdata/a11y-axserver-links-ios27.2.json");

#[test]
fn a_texts_inline_link_is_found_in_its_text_in_utf16_units() {
    let o = observe(LINKS);
    let settings = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("com.apple.Preferences")).expect("Settings");
    let header = all(&settings.root)
        .into_iter()
        .find(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Control which apps")))
        .expect("the header");
    assert_eq!(header.role, Role::Heading);
    assert_eq!(header.native["links"], json!([{"start": 106, "end": 117, "text": "Learn\u{a0}more…"}]));
    let link = &header.children[0];
    assert_eq!(link.role, Role::Link);
    assert!(!link.native.contains_key("links"));
    // Only the header carries links.
    let with_links: Vec<_> = o.windows.iter().flat_map(|w| all(&w.root)).filter(|n| n.native.contains_key("links")).collect();
    assert_eq!(with_links.len(), 1);
}

#[test]
fn links_are_found_in_order_with_their_urls_and_a_link_outside_the_text_is_left_out() {
    let link = |label: &str, url: Option<&str>| {
        let mut v = json!({"class": "UIAccessibilityLinkSubelement", "traits": 2, "label": label, "frame": [0.0, 0.0, 1.0, 1.0]});
        if let Some(u) = url {
            v["url"] = json!(u);
        }
        v
    };
    let text_view = json!({"class": "UITextView", "type": 52, "traits": 0, "label": "Body", "value": "😀 Terms and Terms, or Help",
    "frame": [0.0, 0.0, 100.0, 20.0], "children": [
        link("Terms", Some("https://example.com/a")),
        {"class": "UILabel", "traits": 64, "label": "Terms", "frame": [0.0, 0.0, 1.0, 1.0]},
        link("Terms", None),
        link("Privacy", None),
        link("Help", Some("https://example.com/h")),
    ]});
    let web_link =
        json!({"class": "WebLink", "traits": 2, "label": "More", "frame": [0.0, 0.0, 1.0, 1.0], "children": [link("More", None)]});
    let answer = json!({"t": "observe", "v": 1, "processes": [{"pid": 1, "bundle": "a.b", "role": "app", "tree": {
        "class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0.0, 0.0, 402.0, 874.0], "children": [text_view, web_link]}]}}]});
    let o = match parse(answer.to_string().as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => unreachable!(),
    };
    let field = labeled(&o.windows[0], "Body").expect("the text view");
    assert_eq!(field.role, Role::TextField);
    // In the value (a text view's text), in UTF-16 units: the emoji is two. The plain label between
    // the links isn't one, and "Privacy" isn't in the text.
    assert_eq!(
        field.native["links"],
        json!([
            {"start": 3, "end": 8, "text": "Terms", "url": "https://example.com/a"},
            {"start": 13, "end": 18, "text": "Terms"},
            {"start": 23, "end": 27, "text": "Help", "url": "https://example.com/h"},
        ])
    );
    // A link isn't searched for links: web content's link has a link child with its own label.
    let more = labeled(&o.windows[0], "More").expect("the web link");
    assert!(!more.native.contains_key("links"));
}

// Safari's first-launch sheet on iOS 27.2 (#2431): a UIKit text view whose paragraph element holds
// the text in its value, with no label, and the link subelement "About Safari & Privacy…" as its
// child.
const TEXT_VIEW_LINK: &str = include_str!("../testdata/a11y-axserver-textview-link-ios27.2.json");

#[test]
fn a_text_views_paragraph_finds_its_link_in_its_value() {
    let o = observe(TEXT_VIEW_LINK);
    let safari = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("com.apple.mobilesafari")).expect("Safari");
    let paragraph = all(&safari.root)
        .into_iter()
        .find(|n| n.native.get("class").and_then(Value::as_str) == Some("_AXUITextViewParagraphElement"))
        .expect("the paragraph");
    assert_eq!((paragraph.role, paragraph.label.as_deref()), (Role::Text, None));
    assert!(paragraph.value.as_deref().is_some_and(|v| v.ends_with("About Safari & Privacy…")));
    assert_eq!(paragraph.native["links"], json!([{"start": 81, "end": 104, "text": "About Safari & Privacy…"}]));
    assert_eq!(paragraph.children[0].role, Role::Link);
    // The text view above it holds the same text, but its link is the paragraph's child, not its own.
    let with_links: Vec<_> = all(&safari.root).into_iter().filter(|n| n.native.contains_key("links")).collect();
    assert_eq!(with_links.len(), 1);
}

// An unfolded iPhone Duo's inner screen (#2998), read on iOS 27.1 with Safari's tab menu up and
// then on the home screen: a landscape panel stored portrait (2007 x 2853 pixels at 3x, shown at
// 2853 x 2007 after a quarter turn clockwise). Safari's window and its context menu are laid out
// upright (951 x 669 points); SpringBoard's home screen window keeps the stored panel's space
// (669 x 951 points), and its root scene window gives its frame in the panel's pixels. Frames are
// the device's, in points (pixel bounds over 3); where each shows is the inner screenshot's.
const DUO_INNER: Panel = Panel { raw: (2007, 2853), scale: 3.0, turn: 1 };

fn duo_inner_read() -> Observation {
    let answer = json!({"t": "observe", "v": 1, "processes": [
        {"pid": 12017, "bundle": "com.apple.mobilesafari", "role": "app", "tree": {"class": "App", "type": 1, "children": [
            {"class": "MobileSafariWindow", "type": 2, "frame": [0.0, 0.0, 951.0, 669.0], "children": [
                {"class": "_UIContextMenuCellContentView", "type": 9, "label": "New Tab", "frame": [567.0, 32.0, 250.0, 42.0]},
            ]},
        ]}},
        {"pid": 90, "bundle": "com.apple.springboard", "role": "springboard", "tree": {"class": "App", "type": 1, "children": [
            {"class": "SBHomeScreenWindow", "type": 2, "frame": [0.0, 0.0, 669.0, 951.0], "children": [
                {"class": "SBIconView", "type": 9, "label": "Settings", "frame": [52.0, 417.0, 87.0, 68.0]},
            ]},
            {"class": "UIRootSceneWindow", "type": 2, "frame": [0.0, 0.0, 2007.0, 2853.0], "children": [
                {"class": "UIView", "frame": [30.0, 60.0, 300.0, 90.0]},
            ]},
            // The outer screen's home screen window (466 x 678 points), dark while unfolded.
            {"class": "SBHomeScreenWindow", "type": 2, "frame": [0.0, 0.0, 466.0, 678.0], "children": [
                {"class": "SBIconView", "type": 9, "label": "Settings", "frame": [52.0, 417.0, 87.0, 68.0]},
            ]},
        ]}},
    ]});
    // The helper is told the device type's main screen: the Duo's outer one.
    match parse(answer.to_string().as_bytes(), Screen { scale: 3.0, width_px: 1398, height_px: 2034 }).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => unreachable!(),
    }
}

fn window_of<'a>(o: &'a Observation, class: &str, nth: usize) -> &'a Window {
    o.windows.iter().filter(|w| w.class.as_deref() == Some(class)).nth(nth).expect("the window")
}

#[test]
fn a_duo_inner_screens_springboard_windows_turn_upright_with_the_screen() {
    let mut o = duo_inner_read();
    upright_on(&mut o, DUO_INNER);
    let home = window_of(&o, "SBHomeScreenWindow", 0);
    assert_eq!(home.bounds, Some(Bounds { x: 0, y: 0, width: 2853, height: 2007 }));
    // Stored at (156, 1251) 261 x 204; the inner screenshot shows the icon at about x 1407-1587,
    // y 161-397: a quarter turn clockwise on the 2853-pixel-tall panel.
    let settings = labeled(home, "Settings").expect("Settings").bounds.expect("bounds");
    assert_eq!(settings, Bounds { x: 1398, y: 156, width: 204, height: 261 });
    // The root scene window's frame is the panel in pixels: not scaled again, and turned too.
    let root = window_of(&o, "UIRootSceneWindow", 0);
    assert_eq!(root.bounds, Some(Bounds { x: 0, y: 0, width: 2853, height: 2007 }));
    assert_eq!(root.root.children[0].bounds, Some(Bounds { x: 2853 - 150, y: 30, width: 90, height: 300 }));
}

#[test]
fn an_upright_window_on_the_duo_inner_screen_keeps_its_bounds() {
    // Safari's tab menu: observed at (1701, 96) 750 x 126, drawn at about x 1700-2450, y 95-220 in
    // the inner screenshot, and a tap at its center opened a tab.
    let before = duo_inner_read();
    let mut o = before.clone();
    upright_on(&mut o, DUO_INNER);
    let safari = window_of(&o, "MobileSafariWindow", 0);
    assert_eq!(safari.bounds, Some(Bounds { x: 0, y: 0, width: 2853, height: 2007 }));
    assert_eq!(labeled(safari, "New Tab").and_then(|n| n.bounds), Some(Bounds { x: 1701, y: 96, width: 750, height: 126 }));
    assert_eq!(safari, window_of(&before, "MobileSafariWindow", 0));
    // The outer screen's windows aren't the inner screen's size either way: left alone.
    assert_eq!(window_of(&o, "SBHomeScreenWindow", 1), window_of(&before, "SBHomeScreenWindow", 1));
}

#[test]
fn a_screen_stored_upright_changes_nothing() {
    // An iPhone, or the Duo's inner screen turned a half turn: nothing is sideways to undo.
    let before = duo_inner_read();
    for panel in [Panel { turn: 0, ..DUO_INNER }, Panel { turn: 2, ..DUO_INNER }] {
        let mut o = before.clone();
        upright_on(&mut o, panel);
        assert_eq!(window_of(&o, "SBHomeScreenWindow", 0), window_of(&before, "SBHomeScreenWindow", 0), "{panel:?}");
    }
}

#[test]
fn the_other_quarter_turn_turns_the_other_way() {
    let mut o = duo_inner_read();
    upright_on(&mut o, Panel { turn: 3, ..DUO_INNER });
    let settings = labeled(window_of(&o, "SBHomeScreenWindow", 0), "Settings").expect("Settings").bounds.expect("bounds");
    // (156, 1251, 261 x 204) on a 2007-wide panel turned counter-clockwise.
    assert_eq!(settings, Bounds { x: 1251, y: 2007 - 417, width: 204, height: 261 });
}

#[test]
fn a_panel_reports_its_stored_screen() {
    assert_eq!(DUO_INNER.screen(), Screen { scale: 3.0, width_px: 2007, height_px: 2853 });
}

fn raw(v: Value) -> A11yNode {
    let raw: RawNode = serde_json::from_value(v).expect("a raw node");
    node(&raw, 1, (3.0, 3.0), "k".into(), false)
}

#[test]
fn an_empty_text_input_sends_an_empty_string_and_an_unreadable_one_null() {
    for ty in [kind::TEXT_FIELD, kind::SEARCH_FIELD, kind::TEXT_VIEW] {
        assert_eq!(raw(json!({"type": ty, "value": ""})).value.as_deref(), Some(""), "type {ty}");
        assert_eq!(raw(json!({"type": ty, "value": "  "})).value.as_deref(), Some("  "), "whitespace is kept, type {ty}");
        assert_eq!(raw(json!({"type": ty})).value, None, "type {ty}");
    }
    assert_eq!(raw(json!({"type": kind::TEXT_FIELD, "value": "hi"})).value.as_deref(), Some("hi"));
    // Neighbors: other elements keep treating an empty value as none.
    assert_eq!(raw(json!({"type": kind::STATIC_TEXT, "value": ""})).value, None);
    assert_eq!(raw(json!({"type": kind::BUTTON, "value": "x"})).value.as_deref(), Some("x"));
}

#[test]
fn a_secure_value_is_masked_and_empty_is_null() {
    let n = raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": "hunter2"}));
    assert_eq!(n.value.as_deref(), Some("\u{2022}".repeat(7).as_str()));
    assert_eq!(raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": ""})).value, None);
    assert_eq!(raw(json!({"type": kind::SECURE_TEXT_FIELD})).value, None);
    // Graphemes, not bytes or scalars: an accented letter and a flag are one each.
    assert_eq!(
        raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": "pe\u{301}\u{1f1fa}\u{1f1f8}"})).value.as_deref(),
        Some("\u{2022}\u{2022}\u{2022}")
    );
}

#[test]
fn a_secure_field_showing_its_placeholder_is_empty_not_masked() {
    // Compared before masking: the placeholder's bullets would never equal it.
    let n = raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": "Password", "placeholder": "Password"}));
    assert_eq!(n.value, None);
    let typed = raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": "abc", "placeholder": "Password"}));
    assert_eq!(typed.value.as_deref(), Some("\u{2022}\u{2022}\u{2022}"));
}

#[test]
fn a_value_equal_to_the_placeholder_on_a_text_input_is_empty() {
    let n = raw(json!({"type": kind::TEXT_FIELD, "value": "Email", "placeholder": "Email"}));
    assert_eq!(n.value.as_deref(), Some(""));
    // A non-input keeps it, and a field holding other text keeps that.
    assert_eq!(raw(json!({"type": kind::STATIC_TEXT, "value": "Email", "placeholder": "Email"})).value.as_deref(), Some("Email"));
    assert_eq!(raw(json!({"type": kind::TEXT_FIELD, "value": "me@x.dev", "placeholder": "Email"})).value.as_deref(), Some("me@x.dev"));
}

#[test]
fn a_web_password_input_is_secure_by_its_trait() {
    // Automation type 0 and the private trait bit 24, as iOS 27.2 reads `<input type=password>`.
    let n = raw(json!({"type": 0, "traits": (1u64 << 24) | trait_bit::TEXT_ENTRY, "value": "hunter2", "placeholder": "Password"}));
    assert_eq!(n.native["flags"], json!(["password"]));
    assert_eq!(n.value.as_deref(), Some("\u{2022}".repeat(7).as_str()));
    // The recorded web field beside it, without the bit, is a plain text field.
    let o = observe(WEB_AUTH);
    let field = all(&o.windows[0].root)
        .into_iter()
        .chain(o.windows.iter().flat_map(|w| all(&w.root)))
        .find(|n| n.label.as_deref() == Some("Username") && n.role == Role::TextField)
        .expect("username");
    assert!(!field.native.contains_key("flags"));
    assert_eq!(field.value.as_deref(), Some(""), "its recorded value is the placeholder");
    assert!(super::is_secure(Some(50), 0, None) && super::is_secure(Some(0), 1 << 24, None) && !super::is_secure(Some(49), 0, None));
}

#[test]
fn the_placeholder_is_the_hint_and_a_secure_field_carries_a_password_flag() {
    let n = raw(json!({"type": kind::TEXT_FIELD, "value": "", "placeholder": "Email"}));
    assert_eq!(n.hint.as_deref(), Some("Email"));
    assert_eq!(n.native["placeholder"], "Email", "the native field stays");
    assert!(!n.native.contains_key("flags"));
    assert_eq!(raw(json!({"type": kind::TEXT_FIELD})).hint, None);
    let s = raw(json!({"type": kind::SECURE_TEXT_FIELD, "placeholder": "Password"}));
    assert_eq!((s.hint.as_deref(), &s.native["flags"]), (Some("Password"), &json!(["password"])));
}

// ---- Truncated reads (#4449) ----------------------------------------------------------------

#[test]
fn a_read_that_hit_a_cap_says_so_on_every_window_of_its_process() {
    let truncated = |reasons: Value| {
        let windows = r#"{"class":"UIWindow","type":2,"frame":[0,0,402,874]}"#;
        let tree = format!(r#"{{"class":"App","type":1,"children":[{windows},{windows}]}}"#);
        let mut app: Value = serde_json::from_str(&format!(r#"{{"pid":7,"bundle":"a.b","role":"app","tree":{tree}}}"#)).expect("json");
        if !reasons.is_null() {
            app["truncated"] = reasons;
        }
        let other = process(8, "c.d", "app", &["UIWindow"]);
        read(&[app.to_string(), other])
    };
    let o = truncated(json!(["max_nodes", "max_depth", "max_nodes", "", "max_remote_reads"]));
    let reasons = |w: &Window| w.root.native.get("truncation").cloned();
    let (cut, whole): (Vec<&Window>, Vec<&Window>) = o.windows.iter().partition(|w| w.pid == 7);
    assert_eq!(cut.len(), 2);
    for w in cut {
        assert_eq!(
            reasons(w),
            Some(json!(["max_depth", "max_nodes", "max_remote_reads"])),
            "each once, sorted whatever the helper's order"
        );
    }
    assert!(whole.iter().all(|w| reasons(w).is_none()), "another process's windows are whole");
    assert!(o.errors.is_empty(), "a cut tree is not a failed read");
    // Neighbors: a helper that names none (or an older one that doesn't say) leaves the field out.
    for none in [json!([]), Value::Null] {
        assert!(truncated(none).windows.iter().all(|w| reasons(w).is_none()));
    }
}

#[test]
fn a_class_named_secure_text_field_is_secure_in_the_read_and_in_the_check() {
    // The read and `sim-core`'s field check ask one function (#4503): a masked value and a secure field agree.
    let n = raw(json!({"type": kind::TEXT_FIELD, "class": "UIKit.UISecureTextField", "value": "hunter2"}));
    assert_eq!(n.native["flags"], json!(["password"]));
    assert_eq!(n.value.as_deref(), Some("\u{2022}".repeat(7).as_str()));
    assert!(super::is_secure(Some(kind::TEXT_FIELD), 0, Some("UIKit.UISecureTextField")));
    assert!(!super::is_secure(Some(kind::TEXT_FIELD), 0, Some("UITextField")));
}

/// Every way a node is secure that either rule has known: the automation type, the private trait and a
/// class named `SecureTextField` (`sim-core`'s `node_text` field check has the same table in its tests).
const SECURE_NODES: [(Option<i64>, u64, Option<&str>); 8] = [
    (Some(kind::SECURE_TEXT_FIELD), 0, None),
    (Some(kind::SECURE_TEXT_FIELD), 0, Some("UITextField")),
    (Some(0), 1 << 24, Some("WebAccessibilityObjectWrapper")),
    (Some(kind::TEXT_FIELD), 0, Some("UISecureTextField")),
    (Some(kind::TEXT_FIELD), 0, Some("UIKit.UISecureTextField")),
    (Some(kind::TEXT_FIELD), 0, Some("_UISecureTextField")),
    (None, 0, Some("SecureTextField")),
    (Some(kind::TEXT_FIELD), 0, Some("XCUIElementTypeSecureTextField")),
];

#[test]
fn a_secure_value_is_in_no_output_whichever_rule_names_the_field_secure() {
    for (ty, traits, class) in SECURE_NODES {
        let n = raw(
            json!({"type": ty, "traits": traits | trait_bit::TEXT_ENTRY, "class": class, "value": "hunter2", "placeholder": "Password"}),
        );
        assert!(super::is_secure(ty, traits, class), "{ty:?} {traits} {class:?}");
        assert_eq!(n.native["flags"], json!(["password"]), "{class:?}");
        assert_eq!(n.value.as_deref(), Some("\u{2022}".repeat(7).as_str()), "{class:?}");
        assert!(!serde_json::to_string(&n).expect("json").contains("hunter2"), "{class:?}: the value is nowhere in the node");
    }
    // Neighbors: a plain field, a search field and a web input keep their text.
    for class in ["UITextField", "UISearchBarTextField", "WebAccessibilityObjectWrapper", "UITextView"] {
        let n = raw(json!({"type": kind::TEXT_FIELD, "class": class, "value": "hunter2"}));
        assert!(!super::is_secure(Some(kind::TEXT_FIELD), 0, Some(class)), "{class}");
        assert_eq!(n.value.as_deref(), Some("hunter2"), "{class}");
    }
}

#[test]
fn typed_text_equal_to_the_placeholder_reads_empty_because_the_data_cannot_tell_it_apart() {
    // iOS 27.2 reads an empty field's placeholder out as its value, with the same traits as a field holding
    // that text (`a11y-axserver-keyboard-ios27.2.json` is an empty field, recorded; no capture has a field
    // typed with its own placeholder): nothing in `value`, `placeholder` or `traits` differs, so the read
    // takes the likelier case, an empty field. A user who typed exactly the placeholder reads "" (#4503).
    let empty = raw(json!({"type": kind::TEXT_FIELD, "traits": trait_bit::TEXT_ENTRY, "value": "Search", "placeholder": "Search"}));
    let typed = raw(json!({"type": kind::TEXT_FIELD, "traits": trait_bit::TEXT_ENTRY, "value": "Search", "placeholder": "Search"}));
    assert_eq!(empty.value, typed.value);
    assert_eq!(typed.value.as_deref(), Some(""));
    // A secure field the same way, and never its text either way.
    let secure = raw(json!({"type": kind::SECURE_TEXT_FIELD, "value": "Password", "placeholder": "Password"}));
    assert_eq!(secure.value, None);
    // Text that only differs by case or space is text.
    assert_eq!(raw(json!({"type": kind::TEXT_FIELD, "value": "search", "placeholder": "Search"})).value.as_deref(), Some("search"));
}

// ---- The other Apple platforms (#2522) ----

// Captured by the helper: Settings' Accessibility page on an Apple TV 4K (tvOS 26.5, 1920 x 1080
// points at 2x), and the Home View on an Apple Vision Pro (visionOS 27.2; the helper was told the
// shell was SpringBoard, corrected here).
const TV_SETTINGS: &str = include_str!("../testdata/a11y-axserver-settings-tvos26.5.json");
const VISION_HOME: &str = include_str!("../testdata/a11y-axserver-home-visionos27.2.json");

// Settings on an Apple Watch (watchOS 27.2, 208 x 248 points at 2x), over the watch face.
const WATCH_SETTINGS: &str = include_str!("../testdata/a11y-axserver-settings-watchos27.2.json");

const WATCH: Screen = Screen { scale: 2.0, width_px: 416, height_px: 496 };
const APPLE_4K: Screen = Screen { scale: 2.0, width_px: 3840, height_px: 2160 };

fn observe_on(json: &str, screen: Screen) -> Observation {
    match parse(json.as_bytes(), screen).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

/// The focus engine's element is the input focus, in the app's own tree, not the shell's scene view
/// that holds the app (which has native focus as well).
#[test]
fn on_tvos_the_focus_engines_element_has_the_focus() {
    let o = observe_on(TV_SETTINGS, APPLE_4K);
    let focus = o.focus.as_ref().expect("a focus");
    let window = &o.windows[focus.window];
    assert_eq!(window.bundle_id.as_deref(), Some("com.apple.TVSettings"));
    let node = all(&window.root).into_iter().find(|n| Some(key(n)) == focus.key.as_deref()).expect("the focused node");
    assert_eq!((node.label.as_deref(), node.focused, node.focusable), (Some("Accessibility Shortcut"), Some(true), Some(true)));
    let marked: Vec<_> = o.windows.iter().flat_map(|w| all(&w.root)).filter(|n| n.focused == Some(true)).collect();
    // The table lists the cell twice (`ios_dupes` marks the copy in the frame).
    assert!(marked.iter().all(|n| n.bounds == node.bounds && n.label == node.label), "{marked:?}");
    // PineBoard's windows are the system's.
    assert!(o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some(PINEBOARD)).all(|w| w.kind == WindowKind::System));
}

/// iOS gives native focus to elements that don't have the keyboard, so it isn't input focus there.
#[test]
fn native_focus_is_input_focus_on_tvos_only() {
    let tv: Value = serde_json::from_str(TV_SETTINGS).expect("json");
    let mut phone = tv;
    phone["processes"][0]["bundle"] = json!(SPRINGBOARD);
    let o = observe_on(&phone.to_string(), APPLE_4K);
    assert!(o.windows.iter().flat_map(|w| all(&w.root)).all(|n| n.focused != Some(true)));
}

#[test]
fn visionos_controls_are_behind_its_home_view_and_the_home_view_behind_an_app() {
    let mut o = observe_on(VISION_HOME, APPLE_4K);
    let front = |o: &Observation| o.windows[o.focus.as_ref().expect("a focus").window].bundle_id.clone();
    assert_eq!(front(&o).as_deref(), Some("com.apple.RealityLauncher"));
    AppOrder::default().apply(&mut o, 0);
    let apps: Vec<_> = o.windows.iter().filter(|w| w.kind == WindowKind::Application).filter_map(|w| w.bundle_id.as_deref()).collect();
    assert_eq!(apps.first(), Some(&"com.apple.RealityLauncher"));
    let launcher = o.windows.iter().find(|w| w.bundle_id.as_deref() == Some("com.apple.RealityLauncher")).expect("the Home View");
    assert_eq!(labeled(launcher, "Settings").expect("Settings").actions, ["click"]);

    // An app opened from it (Chrome's process renamed: only its bundle id says what it is).
    let app = VISION_HOME.replace("com.apple.RealityChrome", "com.example.app");
    assert_eq!(front(&observe_on(&app, APPLE_4K)).as_deref(), Some("com.example.app"));
}

#[test]
fn each_platforms_shell_is_known_by_its_process() {
    for (process, bundle) in SHELLS {
        assert_eq!(shell_of_process(process), Some(bundle));
        assert!(is_shell(bundle) && app_depth(bundle) == 0);
    }
    assert_eq!(shell_of_process("Preferences"), None);
    assert!(!is_shell("com.apple.Preferences"));
}

#[test]
fn on_watchos_an_app_is_in_front_of_the_watch_face_and_carousel_is_the_shell() {
    let o = observe_on(WATCH_SETTINGS, WATCH);
    let front = &o.windows[o.focus.as_ref().expect("a focus").window];
    assert_eq!(front.bundle_id.as_deref(), Some("com.apple.NanoSettings"));
    assert!(o.windows.iter().any(|w| w.bundle_id.as_deref() == Some("com.apple.clockface")));
    assert!(o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some("com.apple.Carousel")).all(|w| w.kind == WindowKind::System));
    let row = labeled(front, "Notifications").expect("the row");
    assert_eq!((row.identifier.as_deref(), row.actions.as_slice()), (Some("NOTIFICATIONS_ID"), ["click".to_owned()].as_slice()));
}

/// An observe answer of one app window with one button, on a main screen of `pt` points at 3x.
fn zoomed(px: [f64; 2], pt: [f64; 2], window: [f64; 4], button: [f64; 4]) -> Observation {
    let json = serde_json::json!({"t": "observe", "v": 1, "screen": {"px": px, "pt": pt, "scale": 3.0}, "processes": [{
        "pid": 7, "bundle": "com.example.app", "role": "app",
        "tree": {"children": [{"class": "UIWindow", "frame": window, "children": [{"type": 9, "label": "Go", "frame": button}]}]}}]});
    match parse(json.to_string().as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        other => panic!("{other:?}"),
    }
}

fn boxes(o: &Observation) -> (Option<Bounds>, Option<Bounds>) {
    (o.windows[0].bounds, o.windows[0].root.children[0].bounds)
}

#[test]
fn display_zoom_converts_by_the_live_screen_not_the_device_types() {
    // A zoomed iPhone 17's Settings > Accessibility row, on iOS 27.2.
    let o = zoomed([1206.0, 2622.0], [320.0, 693.0], [0.0, 0.0, 320.0, 693.0], [16.0, 479.75, 288.0, 52.0]);
    let whole = Bounds { x: 0, y: 0, width: 1206, height: 2622 };
    assert_eq!(boxes(&o), (Some(whole), Some(Bounds::from_corners(60, 1815, 1146, 2012))));
    assert_eq!(o.scale, Some(3.76875));
    // On its side: the long side is across.
    let o = zoomed([1206.0, 2622.0], [320.0, 693.0], [0.0, 0.0, 693.0, 320.0], [100.0, 100.0, 100.0, 100.0]);
    assert_eq!(boxes(&o), (Some(Bounds { x: 0, y: 0, width: 2622, height: 1206 }), Some(Bounds::from_corners(378, 377, 757, 754))));
    // A window drawn in pixels: of the picture iOS stretches, 960x2079.
    let o = zoomed([1206.0, 2622.0], [320.0, 693.0], [0.0, 0.0, 960.0, 2079.0], [48.0, 0.0, 864.0, 2079.0]);
    assert_eq!(boxes(&o), (Some(whole), Some(Bounds::from_corners(60, 0, 1146, 2622))));
}

#[test]
fn an_unzoomed_or_another_screen_converts_as_before() {
    let (window, button) = ([0.0, 0.0, 402.0, 874.0], [16.0, 100.0, 100.0, 50.0]);
    let want = (Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }), Some(Bounds { x: 48, y: 300, width: 300, height: 150 }));
    let o = zoomed([1206.0, 2622.0], [402.0, 874.0], window, button);
    assert_eq!((boxes(&o), o.scale), (want, Some(3.0)));
    // Another display than the one asked about, and points no screen has: the device type's scale.
    for (px, pt) in [([2007.0, 2853.0], [669.0, 951.0]), ([1206.0, 2622.0], [0.0, 0.0])] {
        let o = zoomed(px, pt, window, button);
        assert_eq!((boxes(&o), o.scale), (want, None), "{px:?} {pt:?}");
    }
}

#[test]
fn the_pointers_screen_reads_pixels_per_point_either_way_up() {
    // An iPad set to More Space (iOS 27.2).
    let ipad = parse_screen(br#"{"t":"screen","screen":{"px":[1640,2360],"pt":[954,1373],"scale":2}}"#).expect("parses").expect("a screen");
    let (across, down) = ipad.pixels_per_point(1640, 2360).expect("its screen");
    assert!((across - 1640.0 / 954.0).abs() < 1e-9 && (down - 2360.0 / 1373.0).abs() < 1e-9);
    assert_eq!(ipad.pixels_per_point(2360, 1640), Some((down, across)));
    assert_eq!(ipad.pixels_per_point(1206, 2622), None);
    assert_eq!(parse_screen(br#"{"t":"screen","screen":null}"#), Ok(None));
    assert!(parse_screen(br#"{"t":"error","code":"bad_request","message":"unknown op"}"#).is_err());
}
