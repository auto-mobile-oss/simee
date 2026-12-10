//! The two iOS accessibility readers side by side on the same screens (#2746): the host's
//! `AXPTranslator` (`Device::accessibility_tree`, `a11y_tree`'s reader) and the in-device helper
//! (`AxServer`, `observe`'s). Skipped unless `SIMEE_E2E_UDID` names a booted iPhone simulator:
//!
//! ```text
//! SIMEE_E2E_UDID=<udid> SIMEE_AX_SAMPLE_APP=<UpdatesSample-debug.app> SIMEE_AX_PARITY_OUT=<file.json> \
//!   cargo test -p simee-coresim --test ax_parity_e2e -- --ignored --nocapture
//! ```
//!
//! Screens: SpringBoard (Home), Settings, Safari and the SwiftUI sample of
//! `docs/research/swiftui-updates` (built with its `build.sh`; left out when
//! `SIMEE_AX_SAMPLE_APP` isn't set). Per screen it reads both trees back to back and compares the
//! frontmost app's nodes: counts, roles, labels, and the bounds of the nodes both have (same role
//! and label). Latency: each reader's first call in this process (the translator's framework load;
//! the helper's spawn and first read, its build excluded) and `WARM` warm reads per screen. The
//! test asserts nothing about parity; it prints and writes what it measured.
#![cfg(target_os = "macos")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::a11y::A11yNode;
use sim_core::a11y::ios_ax::Observation;
use sim_core::hid::{Button, Direction};
use simee_coresim::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AxServer, Context, Device};

/// Warm reads per reader per screen.
const WARM: usize = 10;
/// Bounds that differ by at most this many pixels on every edge count as the same.
const SLACK_PX: i32 = 2;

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

/// The translator's tree in screen pixels, as `a11y_tree` converts it.
fn translated(device: &Device, width_px: f64) -> A11yNode {
    let root = device.accessibility_tree().expect("the translator reads");
    let points = root.frame.map(|f| f.width).filter(|w| *w > 0.0).expect("an application frame");
    sim_core::a11y::ax::convert(&root, width_px / points)
}

/// The helper's nodes in `bundle`'s windows (the frontmost app's, as the translator reads it).
fn helper_nodes<'a>(o: &'a Observation, bundle: &str) -> Vec<&'a A11yNode> {
    o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some(bundle)).flat_map(|w| all(&w.root)).collect()
}

fn role(n: &A11yNode) -> String {
    serde_json::to_value(n.role).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn histogram(nodes: &[&A11yNode]) -> BTreeMap<String, usize> {
    let mut h = BTreeMap::new();
    for n in nodes {
        *h.entry(role(n)).or_default() += 1;
    }
    h
}

fn labels(nodes: &[&A11yNode]) -> BTreeSet<String> {
    nodes.iter().filter_map(|n| n.label.clone()).collect()
}

/// Compares the two trees: counts, roles, labels each side alone, and the bounds of the nodes
/// matched by role and label (first unmatched node of the helper's with the same pair).
fn compare(ax: &[&A11yNode], srv: &[&A11yNode]) -> Value {
    let (la, ls) = (labels(ax), labels(srv));
    let only_ax: Vec<&String> = la.difference(&ls).collect();
    let only_srv: Vec<&String> = ls.difference(&la).collect();
    let mut used = vec![false; srv.len()];
    let (mut matched, mut same_bounds, mut moved) = (0usize, 0usize, Vec::new());
    let mut role_differs = Vec::new();
    for a in ax.iter().filter(|n| n.label.is_some()) {
        let found = srv.iter().enumerate().find(|(i, s)| !used[*i] && s.role == a.role && s.label == a.label);
        let Some((i, s)) = found else {
            if let Some(s) = srv.iter().find(|s| s.label == a.label) {
                role_differs.push(json!([a.label, role(a), role(s)]));
            }
            continue;
        };
        used[i] = true;
        matched += 1;
        match (a.bounds, s.bounds) {
            (Some(x), Some(y))
                if (x.x - y.x).abs() <= SLACK_PX
                    && (x.y - y.y).abs() <= SLACK_PX
                    && (x.width - y.width).abs() <= SLACK_PX
                    && (x.height - y.height).abs() <= SLACK_PX =>
            {
                same_bounds += 1;
            }
            (x, y) => moved.push(json!([a.label, format!("{x:?}"), format!("{y:?}")])),
        }
    }
    let labeled_ax = ax.iter().filter(|n| n.label.is_some()).count();
    json!({
        "nodes": {"axp": ax.len(), "axserver": srv.len()},
        "labeled": {"axp": labeled_ax, "axserver": srv.iter().filter(|n| n.label.is_some()).count()},
        "roles": {"axp": histogram(ax), "axserver": histogram(srv)},
        "labels": {"axp": la.len(), "axserver": ls.len(), "only_axp": only_ax, "only_axserver": only_srv},
        "matched": matched,
        "same_bounds": same_bounds,
        "bounds_differ": moved,
        "role_differs": role_differs,
    })
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t = Instant::now();
    let out = f();
    (out, ms(t.elapsed()))
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn the_translator_and_the_helper_read_the_same_screens() {
    let Some(udid) = udid() else { return };
    let set = std::env::var("SIMEE_IOS_DEVICE_SET").ok().filter(|s| !s.is_empty());
    let device = Context::open(set.as_deref()).expect("service").device(&udid).expect("device");
    let runtime = device.info().runtime_id;
    eprintln!("{} {runtime}", device.info().name);
    let width_px = device.device_type().expect("device type").screen_width;
    let (program, build_ms) = timed(|| helper(&device));
    let sample = std::env::var("SIMEE_AX_SAMPLE_APP").ok().filter(|s| !s.is_empty());
    if let Some(app) = &sample {
        device.install(app).expect("installs the sample");
    }

    let home = || {
        let hid = device.hid().expect("hid");
        hid.button(Button::Home, Direction::Down).expect("home down");
        std::thread::sleep(Duration::from_millis(80));
        hid.button(Button::Home, Direction::Up).expect("home up");
        std::thread::sleep(Duration::from_secs(2));
    };
    home();

    // First calls, both on SpringBoard: the translator's framework load, then the helper's spawn.
    let (_, axp_first) = timed(|| translated(&device, width_px));
    let ((mut server, first), srv_first) = timed(|| {
        let mut server = AxServer::start(&device, &program).expect("starts");
        let o = server.observe().expect("observes");
        (server, o)
    });
    drop(first);
    eprintln!("first call: axp {axp_first} ms, axserver {srv_first} ms (helper build {build_ms} ms, cached after the first)");

    let mut screens: Vec<(&str, &str)> =
        vec![("SpringBoard", "com.apple.springboard"), ("Settings", "com.apple.Preferences"), ("Safari", "com.apple.mobilesafari")];
    if sample.is_some() {
        screens.push(("SwiftUI sample", "dev.simee.research.updates"));
    }
    let mut rows = Vec::new();
    for (name, bundle) in screens {
        if bundle != "com.apple.springboard" {
            device.launch_with(bundle, &[], &[], true).expect("launches");
            std::thread::sleep(Duration::from_secs(4));
        }
        let ax_tree = translated(&device, width_px);
        let o = server.observe().expect("observes");
        let ax_nodes = all(&ax_tree);
        let srv_nodes = helper_nodes(&o, bundle);
        let all_windows: usize = o.windows.iter().map(|w| w.root.count()).sum();
        let parity = compare(&ax_nodes, &srv_nodes);
        let axp_warm: Vec<f64> = (0..WARM).map(|_| timed(|| translated(&device, width_px)).1).collect();
        let srv_warm: Vec<f64> = (0..WARM).map(|_| timed(|| server.observe().expect("observes")).1).collect();
        eprintln!(
            "{name}: nodes axp {} / axserver {} ({} in every window), matched {}, same bounds {}, warm median axp {} ms / axserver {} ms",
            ax_nodes.len(),
            srv_nodes.len(),
            all_windows,
            parity["matched"],
            parity["same_bounds"],
            median(axp_warm.clone()),
            median(srv_warm.clone())
        );
        rows.push(json!({
            "screen": name,
            "bundle": bundle,
            "parity": parity,
            "axp_nodes": ax_nodes.iter().map(|n| json!([role(n), n.label, n.bounds.map(|b| [b.x, b.y, b.width, b.height])])).collect::<Vec<_>>(),
            "axserver_all_windows_nodes": all_windows,
            "axserver_windows": o.windows.iter().map(|w| json!([w.bundle_id, w.class, w.kind.as_str(), w.root.count()])).collect::<Vec<_>>(),
            "warm_ms": {"axp": axp_warm, "axserver": srv_warm, "axp_median": median(axp_warm.clone()), "axserver_median": median(srv_warm.clone())},
        }));
        if bundle != "com.apple.springboard" {
            home();
        }
    }
    drop(server);
    let out = json!({
        "udid": udid,
        "runtime": runtime,
        "first_ms": {"axp": axp_first, "axserver": srv_first, "axserver_build": build_ms},
        "screens": rows,
    });
    if let Some(path) = std::env::var_os("SIMEE_AX_PARITY_OUT") {
        std::fs::write(path, serde_json::to_vec_pretty(&out).expect("json")).expect("writes the result");
    }
}
