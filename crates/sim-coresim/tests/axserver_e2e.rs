//! The accessibility helper against a real booted iPhone simulator (#2118). Skipped unless
//! `SIMEE_E2E_UDID` names one:
//!
//! ```text
//! SIMEE_E2E_UDID=<udid> cargo test -p simee-coresim --test axserver_e2e -- --ignored --nocapture
//! ```
//!
//! Builds the helper for the device's simulator SDK, then observes SpringBoard's location prompt
//! over Maps (reset with `simctl privacy`, then answered with a tap at the button's bounds), Settings
//! (its window and SpringBoard's), the keyboard after a tap in Settings' search field, and Safari's
//! web content on example.com (needs the network). It relaunches those apps.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sim_core::a11y::A11yNode;
use sim_core::a11y::ios_ax::{Observation, Window, WindowKind};
use sim_core::geometry::Point;
use sim_core::gesture::Phase;
use simee_coresim::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AxServer, Context, Device};

fn udid() -> Option<String> {
    std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty())
}

/// The helper built for the device's simulator SDK, as a caller builds it.
fn helper(device: &Device) -> PathBuf {
    let sdk = sim_netshape::Sdk::for_runtime(&device.info().runtime_id).expect("an iOS runtime");
    let dir = sim_netshape::cache_dir();
    std::fs::create_dir_all(&dir).expect("cache dir");
    let plist = dir.join("axserver.entitlements");
    std::fs::write(&plist, AXSERVER_ENTITLEMENTS).expect("entitlements");
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    let source = format!("{AXSERVER_SOURCE}\n/* entitlements:\n{AXSERVER_ENTITLEMENTS}*/\n");
    sim_netshape::objc_tool(sdk, "axserver", &source, &["-framework", "Foundation", &section]).expect("builds")
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    let mut out = vec![n];
    for c in &n.children {
        out.extend(all(c));
    }
    out
}

fn of<'a>(o: &'a Observation, bundle: &str) -> Vec<&'a Window> {
    o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some(bundle)).collect()
}

/// Observes until `done` says what it wanted is there, for up to 20 s.
fn until<T>(server: &mut AxServer, what: &str, done: impl Fn(&Observation) -> Option<T>) -> (Observation, T) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let started = Instant::now();
        let o = server.observe().expect("observes");
        let took = started.elapsed();
        if let Some(t) = done(&o) {
            let nodes: usize = o.windows.iter().map(|w| w.root.count()).sum();
            eprintln!(
                "{what}: {} windows, {nodes} nodes, {} errors, observe {} ms (helper {:.0} ms)",
                o.windows.len(),
                o.errors.len(),
                took.as_millis(),
                o.helper_ms
            );
            return (o, t);
        }
        assert!(Instant::now() < deadline, "{what}: not seen in 20 s; last read {:?}", summary(&o));
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn summary(o: &Observation) -> Vec<String> {
    o.windows.iter().map(|w| format!("{:?} {:?} {:?} {}", w.bundle_id, w.class, w.kind, w.root.count())).collect()
}

fn labeled(o: &Observation, label: &str) -> bool {
    o.windows.iter().flat_map(|w| all(&w.root)).any(|n| n.label.as_deref() == Some(label))
}

/// Declines every alert up (at most 5), each at its button's bounds.
fn clear_alerts(device: &Device, server: &mut AxServer) {
    for _ in 0..5 {
        let o = server.observe().expect("observes");
        let Some(deny) = o
            .windows
            .iter()
            .filter(|w| w.kind == WindowKind::Alert)
            .flat_map(|w| all(&w.root))
            .find(|n| matches!(n.label.as_deref(), Some("Don’t Allow" | "Allow Once")) && n.bounds.is_some())
            .cloned()
        else {
            return;
        };
        eprintln!("declining {:?}", deny.label);
        tap(device, &deny);
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn tap(device: &Device, n: &A11yNode) {
    let ty = device.device_type().expect("device type");
    let b = n.bounds.expect("bounds");
    let (x, y) = b.center();
    let at = Point { x: f64::from(x) / ty.screen_width, y: f64::from(y) / ty.screen_height };
    let hid = device.hid().expect("hid");
    hid.touch(at, Phase::Down).expect("down");
    std::thread::sleep(Duration::from_millis(60));
    hid.touch(at, Phase::Up).expect("up");
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn observes_the_app_springboard_the_keyboard_an_alert_and_web_content() {
    let Some(udid) = udid() else { return };
    let set = std::env::var("SIMEE_IOS_DEVICE_SET").ok().filter(|s| !s.is_empty());
    let device = Context::open(set.as_deref()).expect("service").device(&udid).expect("device");
    eprintln!("{} {}", device.info().name, device.info().runtime_id);
    let program = helper(&device);
    let mut server = AxServer::start(&device, &program).expect("starts");
    server.ping().expect("pong");

    // SpringBoard's location prompt over Maps, answered at its button's bounds.
    let reset = sim_apple_tooling::xcode_host::xcrun()
        .args(["simctl", "privacy", &udid, "reset", "location", "com.apple.Maps"])
        .status()
        .expect("simctl privacy");
    assert!(reset.success());
    device.launch_with("com.apple.Maps", &[], &[], true).expect("launch Maps");
    let (o, allow) = until(&mut server, "alert", |o| {
        let alert = o.windows.iter().find(|w| w.kind == WindowKind::Alert)?;
        all(&alert.root).into_iter().find(|n| n.label.as_deref() == Some("Allow Once")).cloned()
    });
    let alert = o.windows.iter().find(|w| w.kind == WindowKind::Alert).expect("alert");
    assert_eq!(alert.bundle_id.as_deref(), Some("com.apple.springboard"));
    assert!(alert.focused);
    tap(&device, &allow);
    until(&mut server, "alert answered", |o| (!labeled(o, "Allow Once")).then_some(()));
    // Maps on iOS 27.2 asks for contacts next: decline whatever else is asked.
    clear_alerts(&device, &mut server);

    // Settings, and SpringBoard's windows beside it.
    device.launch_with("com.apple.Preferences", &[], &[], true).expect("launch Settings");
    let (o, field) = until(&mut server, "Settings", |o| {
        // Once Maps has gone (both are on screen while the switch animates).
        if o.windows.iter().any(|w| w.kind == WindowKind::Application && w.bundle_id.as_deref() != Some("com.apple.Preferences")) {
            return None;
        }
        let app = of(o, "com.apple.Preferences");
        let field = app.iter().flat_map(|w| all(&w.root)).find(|n| n.role == sim_core::a11y::Role::TextField && n.bounds.is_some())?;
        Some(field.clone())
    });
    assert!(of(&o, "com.apple.springboard").iter().all(|w| w.kind == WindowKind::System));
    assert!(!of(&o, "com.apple.springboard").is_empty(), "SpringBoard's windows");
    assert!(
        of(&o, "com.apple.Preferences").iter().any(|w| w.kind == WindowKind::Application && w.focused),
        "{:?} {:?}",
        summary(&o),
        o.focus
    );

    // The keyboard, in Settings' own tree, with the field being edited as the focus.
    tap(&device, &field);
    let (o, keys) = until(&mut server, "keyboard", |o| {
        let kb = o.windows.iter().find(|w| w.kind == WindowKind::Keyboard)?;
        let keys = all(&kb.root).into_iter().filter(|n| n.role == sim_core::a11y::Role::Button && n.label.is_some()).count();
        let focus = o.focus.as_ref()?;
        (focus.key.is_some() && keys > 20).then_some(keys)
    });
    let kb = o.windows.iter().find(|w| w.kind == WindowKind::Keyboard).expect("keyboard");
    assert_eq!(kb.bundle_id.as_deref(), Some("com.apple.Preferences"));
    eprintln!("keyboard: {keys} keys, focus {:?}", o.focus);

    // Safari: the page is another process's tree, hung under the web view.
    device.open_url("https://example.com").expect("open example.com");
    let (_, page) = until(&mut server, "web content", |o| {
        let safari = of(o, "com.apple.mobilesafari");
        let n =
            safari.iter().flat_map(|w| all(&w.root)).find(|n| n.label.as_deref() == Some("Learn more") && n.native.contains_key("pid"))?;
        Some((n.native["pid"].clone(), n.role))
    });
    eprintln!("web content: pid {} role {:?}", page.0, page.1);
    assert_eq!(page.1, sim_core::a11y::Role::Link);
}
