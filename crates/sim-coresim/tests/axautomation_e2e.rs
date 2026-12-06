//! Automation mode (#2120) against a real booted iPhone simulator. Skipped unless `SIMEE_E2E_UDID`
//! names one:
//!
//! ```text
//! SIMEE_E2E_UDID=<udid> [SIMEE_E2E_MAESTRO=$(which maestro) DEVELOPER_DIR=<Xcode>/Contents/Developer] \
//!   cargo test -p simee-coresim --test axautomation_e2e -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each test sets the device's switches with the helper's one-shot setter first and leaves them off.
//! The restore after a watch needs testmanagerd not running (a device that hasn't run an XCUITest
//! runner since it booted): while it runs, an observer's exit resets nothing.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::a11y::ios_automation::{self, Marker, Switches};
use simee_coresim::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AutomationMode, AxServer, Context, Device};

const OFF: Switches = Switches { automation: false, app_accessibility: false };
const APP: Switches = Switches { automation: false, app_accessibility: true };
const ON: Switches = Switches { automation: true, app_accessibility: true };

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

/// The booted device, its helper, and a private state directory for the markers.
fn setup() -> Option<(Device, PathBuf, PathBuf)> {
    let Some(udid) = udid() else {
        eprintln!("SIMEE_E2E_UDID unset: skipped");
        return None;
    };
    let state = std::env::temp_dir().join(format!("simee-axauto-e2e-{}", std::process::id()));
    sim_core::state_dir::use_state_dir(state.clone()).expect("state dir");
    let device = Context::new().expect("service").device(&udid).expect("device");
    let program = helper(&device);
    Some((device, program, state))
}

/// Runs the helper as the one-shot setter (or reader) and says what it left.
fn switches(device: &Device, program: &Path, args: &[String]) -> Switches {
    let out = device.exec_within(program.to_str().expect("utf-8"), args, &[], Duration::from_secs(10)).expect("setter runs");
    ios_automation::parse_set(&out.stdout).expect("setter's line")
}

/// Sets the switches as another client would.
fn set(device: &Device, program: &Path, to: Switches) -> Switches {
    switches(device, program, &ios_automation::set_args(to))
}

/// The switches now.
fn read(device: &Device, program: &Path) -> Switches {
    switches(device, program, &ios_automation::read_args())
}

fn marker(state: &Path, device: &Device) -> PathBuf {
    state.join("ios-automation").join(ios_automation::marker_name(&device.udid()).expect("a udid"))
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn asserting_turns_it_on_and_puts_back_off_or_on() {
    let Some((device, program, state)) = setup() else { return };
    for prior in [OFF, APP, ON] {
        assert_eq!(set(&device, &program, prior), prior);
        let mut server = AxServer::start_with(&device, &program, AutomationMode::Assert).expect("asserts");
        assert!(marker(&state, &device).exists(), "the assert holds a marker");
        assert_eq!(server.observe().expect("observes").automation, Some(true));
        // While it's held, a second assert is refused and a reporter coexists.
        match AxServer::start_with(&device, &program, AutomationMode::Assert) {
            Err(e) => assert!(e.to_string().contains("busy: "), "{e}"),
            Ok(_) => panic!("a second assert was let through"),
        }
        let reporter = AxServer::start(&device, &program).expect("a reporter coexists");
        assert_eq!(reporter.automation(), Some(true));
        drop(reporter);
        // Watching makes the helper's exit reset the switches: the restore runs after it.
        let (tx, _rx) = mpsc::channel();
        let triggers = server.triggers(tx).expect("watches");
        drop(triggers);
        drop(server);
        assert!(!marker(&state, &device).exists(), "the marker goes once the switches are back");
        let after = read(&device, &program);
        eprintln!("prior {prior:?}: after the assert {after:?}");
        assert_eq!(after, prior);
    }
    set(&device, &program, OFF);
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn a_sigkilled_asserting_helper_is_put_back_by_the_host() {
    let Some((device, program, _state)) = setup() else { return };
    assert_eq!(set(&device, &program, APP), APP);
    let mut server = AxServer::start_with(&device, &program, AutomationMode::Assert).expect("asserts");
    let (tx, _rx) = mpsc::channel();
    let triggers = server.triggers(tx).expect("watches");
    let pid = server.pid().expect("pid");
    // The helper's pid, which this test started.
    std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status().expect("kill");
    std::thread::sleep(Duration::from_millis(500));
    drop(triggers);
    drop(server);
    let after = read(&device, &program);
    eprintln!("after SIGKILL and drop: {after:?}");
    assert_eq!(after, APP);
    set(&device, &program, OFF);
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn a_crashed_asserts_marker_is_undone_by_the_next_start() {
    let Some((device, program, state)) = setup() else { return };
    assert_eq!(set(&device, &program, OFF), OFF);
    // A simee process that asserted and died: its helper is gone (SIGKILL: no restore of its own)
    // and its marker names a pid no process has.
    let mut server = AxServer::start_with(&device, &program, AutomationMode::Assert).expect("asserts");
    let (tx, _rx) = mpsc::channel();
    let triggers = server.triggers(tx).expect("watches");
    let pid = server.pid().expect("pid");
    std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status().expect("kill");
    std::mem::forget(triggers);
    std::mem::forget(server);
    let path = marker(&state, &device);
    let held = Marker::from_json(&std::fs::read_to_string(&path).expect("marker")).expect("reads");
    std::fs::write(&path, Marker { owner_pid: i32::MAX as u32, ..held }.to_json()).expect("write");
    // Simulate the state a crash leaves when testmanagerd suppressed the exit reset: still on.
    assert_eq!(set(&device, &program, ON), ON);
    let server = AxServer::start(&device, &program).expect("starts");
    assert_eq!(server.automation(), Some(false), "the next start put the prior switches back first");
    assert!(!path.exists(), "and removed the marker");
    drop(server);
    set(&device, &program, OFF);
}

#[test]
#[ignore = "needs a booted iPhone simulator; run with --ignored"]
fn a_reporter_that_watched_keeps_another_clients_automation_mode() {
    let Some((device, program, state)) = setup() else { return };
    // Another client (a runner, the spike's tool) has it on.
    assert_eq!(set(&device, &program, ON), ON);
    let mut server = AxServer::start(&device, &program).expect("starts");
    assert_eq!(server.automation(), Some(true));
    let (tx, _rx) = mpsc::channel();
    let triggers = server.triggers(tx).expect("watches");
    assert!(server.settle(Duration::from_millis(500)).expect("settles").automation);
    drop(triggers);
    drop(server);
    assert!(!marker(&state, &device).exists(), "a reporter writes no marker");
    let after = read(&device, &program);
    eprintln!("after a reporter watched: {after:?}");
    assert_eq!(after, ON);
    set(&device, &program, OFF);
}

/// Coexisting with an XCUITest runner: Maestro's `hierarchy` starts its XCTest driver, which turns
/// automation mode on for its session and both switches off when it ends. An assert turns it on
/// again at the next read and still restores the prior switches. Needs `SIMEE_E2E_MAESTRO`, the
/// `maestro` binary (1.41 or later).
#[test]
#[ignore = "needs a booted iPhone simulator and Maestro; run with --ignored"]
fn an_assert_outlasts_an_xcuitest_runners_session() {
    let Some((device, program, _state)) = setup() else { return };
    let Some(maestro) = std::env::var_os("SIMEE_E2E_MAESTRO") else {
        eprintln!("SIMEE_E2E_MAESTRO unset: skipped");
        return;
    };
    assert_eq!(set(&device, &program, OFF), OFF);
    let mut server = AxServer::start_with(&device, &program, AutomationMode::Assert).expect("asserts");
    let (tx, _rx) = mpsc::channel();
    let triggers = server.triggers(tx).expect("watches");
    let status = std::process::Command::new(&maestro)
        .args(["--device", &device.udid(), "hierarchy"])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("maestro runs");
    assert!(status.success(), "maestro hierarchy: {status}");
    let between = read(&device, &program);
    eprintln!("after the runner's session: {between:?}");
    let o = server.observe().expect("observes");
    assert_eq!(o.automation, Some(true), "the read turned it on again");
    drop(triggers);
    drop(server);
    let after = read(&device, &program);
    eprintln!("after the assert: {after:?}");
    assert_eq!(after, OFF);
}
