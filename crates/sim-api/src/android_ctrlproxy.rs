//! `ctrlproxy` on Android (#3324): CtrlProxy's APK (`scripts/ondevice-build.sh android`) installed,
//! its accessibility service enabled beside the ones already there, read back and taken off again.
//! The method row is the iOS runner's (#2458); Android's actions are install, enable, status and
//! remove. The steps are `sim_android::ctrlproxy::setup`, the readings `sim_core::ctrlproxy::android`.
//!
//! Two paths (#2428), both adb's: native runs the shell and the install over simee's own adb client
//! (a device simee's emu runs), stock through the `adb` binary. The status probe's port forward is the
//! binary's on both; without one the probe says so and `answering` is false.

use std::path::Path;

use serde_json::{Value, json};
use sim_android::ctrlproxy::setup::{self, Report};
use sim_android::{Android, Device};
use sim_core::ctrlproxy::android::{Action, State};
use sim_core::platform::Platform;

use crate::params::{need_str, str_param};

/// What a call asks for, checked before adb is looked for.
struct Request {
    action: Action,
    apk: Option<String>,
    port: Option<u16>,
    version: Option<String>,
}

fn parse(p: &Value) -> Result<Request, String> {
    let action = Action::parse(str_param(p, "action"))?;
    let apk = match action {
        Action::Install => Some(need_str(p, "apk").map_err(|_| {
            "`ctrlproxy {action: install}` needs `apk`: the APK from `scripts/ondevice-build.sh android` (its `android-apk` line, control-proxy-debug.apk)".to_owned()
        })?),
        _ => str_param(p, "apk"),
    };
    let port = match p.get("port").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            Some(v.as_u64().and_then(|n| u16::try_from(n).ok()).filter(|n| *n != 0).ok_or("`port` must be a host port from 1 to 65535")?)
        }
    };
    Ok(Request { action, apk: apk.map(str::to_owned), port, version: str_param(p, "version").map(str::to_owned) })
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    crate::backend::run(
        "ctrlproxy",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| d.adb_native(),
            // The status probe's forward runs the `adb` binary, which simee's own client has none of.
            |_: &mut (), adb| run(&adb, d.adb_stock(android).as_ref().unwrap_or(&adb), &req),
        ),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| run(&adb, &adb, &req)),
    )
}

fn run(adb: &sim_android::apps::Adb, tunnel: &sim_android::apps::Adb, req: &Request) -> Result<Value, String> {
    match req.action {
        Action::Install => {
            let apk = req.apk.as_deref().ok_or("`apk` is missing")?;
            setup::install(adb, Path::new(apk))?;
            Ok(json!({"action": "install", "installed": true, "apk": apk}))
        }
        Action::Enable => {
            let e = setup::enable(adb)?;
            Ok(json!({"action": "enable", "enabled": true, "changed": e.changed, "services_before": e.before, "services": e.after}))
        }
        Action::Status => Ok(status_json(&setup::status(adb, tunnel, req.port, setup::PROBE)?, req.version.as_deref())),
        Action::Remove => {
            let r = setup::remove(adb)?;
            Ok(json!({"action": "remove", "disabled": r.disabled, "uninstalled": r.uninstalled, "services": r.services}))
        }
    }
}

fn status_json(r: &Report, expected: Option<&str>) -> Value {
    let state = r.status.state(expected);
    json!({
        "action": "status",
        "state": state.name(),
        "installed": r.status.installed,
        "version_name": r.status.version_name,
        "version_code": r.status.version_code,
        "version_mismatch": state == State::VersionMismatch,
        "enabled": r.status.enabled,
        "bound": r.status.bound,
        "answering": r.status.answering,
        "services": r.services,
        // The probe's own forward: a free host port each run, so parity leaves it out.
        "probe_port": r.port,
        "supported_commands": r.supported_commands,
        "probe_error": r.probe_error,
    })
}

/// Run against `sim_android::testing`'s fake adb and emulator, which are unix only.
#[cfg(all(test, unix))]
mod tests {
    use std::net::TcpListener;

    use sim_android::testing::{FAKE_CTRLPROXY_ADB, FakeAdb, FakeEmulator, fake_adb, fake_emulator, fake_stock_emulator, write_script};
    use tungstenite::Message;

    use super::*;
    use crate::{Session, call_method as call};

    const SERVICE: &str = "dev.jasonpearson.automobile.ctrlproxy/dev.jasonpearson.automobile.ctrlproxy.CtrlProxy";
    const TALKBACK: &str = "com.google.android.marvin.talkback/com.google.android.marvin.talkback.TalkBackService";

    struct Fixture {
        s: Session,
        root: sim_core::scratch::Scratch,
        adb: FakeAdb,
        /// adb bound to the device, for the reset target.
        device_adb: sim_android::apps::Adb,
        emulator: FakeEmulator,
    }

    /// A session over a running AVD `phone` whose adb is the CtrlProxy guest; `stock` makes it the stock emulator's.
    fn fixture(tag: &str, stock: bool) -> Fixture {
        let root = sim_core::scratch::Scratch::short(&format!("sa-ctrl-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let adb = fake_adb(&android);
        write_script(&root.join("sdk/platform-tools/adb"), FAKE_CTRLPROXY_ADB);
        let emulator = if stock { fake_stock_emulator(&android, "phone") } else { fake_emulator(&android, "phone") };
        let mut again = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        again.running_dir = Some(root.join("running"));
        let device = again.device("phone").expect("device");
        let device_adb = device.adb(&again).expect("adb");
        Fixture { s: Session::with_android(android), root, adb, device_adb, emulator }
    }

    impl Fixture {
        fn tools(&self) -> std::path::PathBuf {
            self.root.join("sdk/platform-tools")
        }

        fn run(&mut self, p: Value) -> Result<Value, String> {
            let mut p = p;
            p["device"] = json!("phone");
            p["platform"] = json!("android");
            call(&mut self.s, "ctrlproxy", &p)
        }

        fn apk(&self) -> String {
            let apk = self.root.join("control-proxy-debug.apk");
            std::fs::write(&apk, b"PK").expect("apk");
            apk.to_string_lossy().into_owned()
        }
    }

    #[test]
    fn install_enable_status_and_remove_run_the_exact_adb_lines() {
        let mut f = fixture("flow", true);
        std::fs::write(f.tools().join("services"), format!("{TALKBACK}\n")).expect("services");
        std::fs::write(f.tools().join("a11y"), "1\n").expect("a11y");
        let apk = f.apk();

        let r = f.run(json!({"action": "install", "apk": apk})).expect("install");
        assert_eq!((r["installed"].clone(), r["backend_used"].clone()), (json!(true), json!("stock")), "{r}");

        let r = f.run(json!({"action": "enable"})).expect("enable");
        assert_eq!((r["changed"].clone(), r["services"].clone()), (json!(true), json!([TALKBACK, SERVICE])), "{r}");
        assert_eq!(r["services_before"], json!([TALKBACK]));

        // The listener is the status probe's; this fake guest has none, so it is found and not answering.
        let r = f.run(json!({"action": "status", "port": 1})).expect("status");
        assert_eq!(
            (r["state"].clone(), r["installed"].clone(), r["enabled"].clone(), r["bound"].clone(), r["answering"].clone()),
            (json!("bound"), json!(true), json!(true), json!(true), json!(false)),
            "{r}"
        );
        assert_eq!(r["version_name"], "0.0.1");
        assert!(r["probe_error"].is_string(), "{r}");

        let r = f.run(json!({"action": "remove"})).expect("remove");
        assert_eq!(
            (r["disabled"].clone(), r["uninstalled"].clone(), r["services"].clone()),
            (json!(true), json!(true), json!([TALKBACK])),
            "{r}"
        );

        assert_eq!(
            f.adb.calls(),
            [
                format!("install -r {apk}"),
                "shell dumpsys package dev.jasonpearson.automobile.ctrlproxy".to_owned(),
                "shell settings get secure enabled_accessibility_services".to_owned(),
                format!("shell settings put secure enabled_accessibility_services {TALKBACK}:{SERVICE}"),
                // Read back until it has stayed.
                GET_SERVICES.to_owned(),
                GET_SERVICES.to_owned(),
                GET_SERVICES.to_owned(),
                "shell settings get secure accessibility_enabled".to_owned(),
                "shell dumpsys package dev.jasonpearson.automobile.ctrlproxy".to_owned(),
                "shell settings get secure enabled_accessibility_services".to_owned(),
                "shell dumpsys accessibility".to_owned(),
                "forward tcp:1 tcp:8765".to_owned(),
                "forward --remove tcp:1".to_owned(),
                "shell settings get secure enabled_accessibility_services".to_owned(),
                format!("shell settings put secure enabled_accessibility_services {TALKBACK}"),
                "shell dumpsys package dev.jasonpearson.automobile.ctrlproxy".to_owned(),
                "shell pm uninstall dev.jasonpearson.automobile.ctrlproxy".to_owned(),
            ]
        );
    }

    const PKG_DUMP: &str = "shell dumpsys package dev.jasonpearson.automobile.ctrlproxy";
    const GET_SERVICES: &str = "shell settings get secure enabled_accessibility_services";

    #[test]
    fn enabling_on_a_fresh_device_writes_both_rows_and_twice_changes_nothing() {
        let mut f = fixture("enable", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        let r = f.run(json!({"action": "enable"})).expect("enable");
        assert_eq!(
            (r["changed"].clone(), r["services_before"].clone(), r["services"].clone()),
            (json!(true), json!([]), json!([SERVICE])),
            "{r}"
        );
        let calls = f.adb.calls();
        assert_eq!(
            calls[1..],
            [
                PKG_DUMP.to_owned(),
                GET_SERVICES.to_owned(),
                format!("shell settings put secure enabled_accessibility_services {SERVICE}"),
                GET_SERVICES.to_owned(),
                GET_SERVICES.to_owned(),
                GET_SERVICES.to_owned(),
                "shell settings get secure accessibility_enabled".to_owned(),
                "shell settings put secure accessibility_enabled 1".to_owned(),
            ]
        );
        let r = f.run(json!({"action": "enable"})).expect("again");
        assert_eq!((r["changed"].clone(), r["services"].clone()), (json!(false), json!([SERVICE])), "{r}");
        assert!(f.adb.calls()[9..].iter().all(|c| !c.contains(" put ")), "{:?}", f.adb.calls());
    }

    /// #4732: Bazel's debug key isn't the one Gradle's builds had.
    #[test]
    fn another_keys_ctrlproxy_is_left_alone_and_the_error_says_to_uninstall_it() {
        let mut f = fixture("other-key", true);
        let apk = f.apk();
        std::fs::write(f.tools().join("installed"), "0.0.1\n").expect("installed");
        std::fs::write(f.tools().join("other-key"), "").expect("flag");
        let e = f.run(json!({"action": "install", "apk": apk})).expect_err("refused");
        assert!(e.contains("signed with another key") && e.contains("uninstall it first with `simee ctrlproxy <device> remove`"), "{e}");
        assert!(e.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"), "{e}");
        assert_eq!(f.adb.calls(), [format!("install -r {apk}")], "nothing is uninstalled");
        f.run(json!({"action": "remove"})).expect("remove");
        f.run(json!({"action": "install", "apk": apk})).expect("installs once it is gone");
    }

    /// #2456: just after an install, API 36 wrote back the list it had read before the package came.
    #[test]
    fn a_service_the_system_drops_again_is_written_again() {
        let mut f = fixture("enable-dropped", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        std::fs::write(f.tools().join("drops"), "").expect("flag");
        let r = f.run(json!({"action": "enable"})).expect("enable");
        assert_eq!((r["changed"].clone(), r["services"].clone()), (json!(true), json!([SERVICE])), "{r}");
        assert_eq!(std::fs::read_to_string(f.tools().join("services")).expect("services").trim(), SERVICE);
    }

    #[test]
    fn enabling_needs_the_package() {
        let mut f = fixture("enable-missing", true);
        let e = f.run(json!({"action": "enable"})).expect_err("not installed");
        assert!(e.contains("isn't installed") && e.contains("install first"), "{e}");
        assert_eq!(f.adb.calls(), [PKG_DUMP], "nothing was written");
    }

    #[test]
    fn status_without_the_apk_stops_at_the_package() {
        let mut f = fixture("missing", true);
        let r = f.run(json!({})).expect("status is the default");
        assert_eq!(
            (r["state"].clone(), r["installed"].clone(), r["enabled"].clone(), r["answering"].clone()),
            (json!("missing"), json!(false), json!(false), json!(false)),
            "{r}"
        );
        assert_eq!(r["version_name"], Value::Null);
        assert_eq!(f.adb.calls(), [PKG_DUMP]);
    }

    #[test]
    fn status_of_an_installed_but_disabled_service_does_not_probe() {
        let mut f = fixture("disabled", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        std::fs::write(f.tools().join("services"), format!("{TALKBACK}\n")).expect("services");
        let r = f.run(json!({"action": "status"})).expect("status");
        assert_eq!(
            (r["state"].clone(), r["installed"].clone(), r["enabled"].clone(), r["bound"].clone()),
            (json!("installed"), json!(true), json!(false), json!(false)),
            "{r}"
        );
        assert_eq!(r["services"], json!([TALKBACK]));
        assert_eq!(r["probe_port"], Value::Null);
        assert!(f.adb.calls().iter().all(|c| !c.contains("forward") && !c.contains("dumpsys accessibility")), "{:?}", f.adb.calls());
    }

    #[test]
    fn an_enabled_service_the_system_never_bound_reads_as_enabled() {
        let mut f = fixture("unbound", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        f.run(json!({"action": "enable"})).expect("enable");
        std::fs::write(f.tools().join("unbound"), "").expect("flag");
        let r = f.run(json!({"action": "status", "port": 1})).expect("status");
        assert_eq!((r["state"].clone(), r["enabled"].clone(), r["bound"].clone()), (json!("enabled"), json!(true), json!(false)), "{r}");
    }

    #[test]
    fn status_reports_answering_when_the_port_greets_with_connected() {
        let mut f = fixture("answering", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        f.run(json!({"action": "enable"})).expect("enable");
        // The fake adb accepts the forward and does nothing; the "device" is this socket on the host port.
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut ws = tungstenite::accept(stream).expect("handshake");
            let hello =
                json!({"type": "connected", "id": 1, "supportedCommands": ["request_tap_coordinates", "request_swipe"], "timestamp": 1});
            ws.send(Message::text(hello.to_string())).expect("greeting");
            // Keep the socket until the client has read the greeting and left.
            let _ = ws.read();
        });
        let r = f.run(json!({"action": "status", "port": port})).expect("status");
        assert_eq!(
            (r["state"].clone(), r["answering"].clone(), r["supported_commands"].clone(), r["probe_port"].clone()),
            (json!("answering"), json!(true), json!(2), json!(port)),
            "{r}"
        );
        assert_eq!(r["probe_error"], Value::Null);
        let calls = f.adb.calls();
        assert_eq!(calls[calls.len() - 2..], [format!("forward tcp:{port} tcp:8765"), format!("forward --remove tcp:{port}")]);
        server.join().expect("server");
    }

    #[test]
    fn an_expected_version_that_differs_is_a_mismatch() {
        let mut f = fixture("version", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        let r = f.run(json!({"version": "9.9.9"})).expect("status");
        assert_eq!(
            (r["state"].clone(), r["version_mismatch"].clone(), r["version_name"].clone()),
            (json!("version_mismatch"), json!(true), json!("0.0.1")),
            "{r}"
        );
        let r = f.run(json!({"version": "0.0.1"})).expect("status");
        assert_eq!((r["state"].clone(), r["version_mismatch"].clone()), (json!("installed"), json!(false)), "{r}");
    }

    #[test]
    fn removing_with_nothing_enabled_deletes_the_list_and_leaves_the_rest() {
        let mut f = fixture("remove", true);
        let apk = f.apk();
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        f.run(json!({"action": "enable"})).expect("enable");
        let r = f.run(json!({"action": "remove"})).expect("remove");
        assert_eq!((r["disabled"].clone(), r["uninstalled"].clone(), r["services"].clone()), (json!(true), json!(true), json!([])), "{r}");
        let calls = f.adb.calls();
        assert!(calls.contains(&"shell settings delete secure enabled_accessibility_services".to_owned()), "{calls:?}");
        assert!(calls.contains(&"shell settings put secure accessibility_enabled 0".to_owned()), "{calls:?}");
        assert!(!f.tools().join("installed").exists());
        // Again: nothing to take out, nothing to uninstall, nothing written.
        let before = f.adb.calls().len();
        let r = f.run(json!({"action": "remove"})).expect("remove again");
        assert_eq!((r["disabled"].clone(), r["uninstalled"].clone()), (json!(false), json!(false)), "{r}");
        assert!(f.adb.calls()[before..].iter().all(|c| !c.contains(" put ") && !c.contains("uninstall")), "{:?}", f.adb.calls());
    }

    #[test]
    fn a_failed_install_says_why_and_enables_nothing() {
        let mut f = fixture("broken", true);
        std::fs::write(f.tools().join("broken"), "").expect("flag");
        let apk = f.apk();
        let e = f.run(json!({"action": "install", "apk": apk})).expect_err("refused");
        assert!(e.contains("INSTALL_FAILED_OLDER_SDK"), "{e}");
    }

    #[test]
    fn bad_calls_are_refused_before_adb_runs() {
        let mut f = fixture("params", true);
        for (p, says) in [
            (json!({"action": "install"}), "needs `apk`"),
            (json!({"action": "install", "apk": "/x/app.aab"}), "isn't an .apk"),
            (json!({"action": "start"}), "install, enable, status or remove"),
            (json!({"port": 70000}), "`port` must be a host port"),
            (json!({"port": "80"}), "`port` must be a whole number"),
        ] {
            let e = f.run(p.clone()).expect_err(&p.to_string());
            assert!(e.contains(says), "{p}: {e}");
        }
        assert!(f.adb.calls().is_empty(), "{:?}", f.adb.calls());
    }

    /// The guest behind a fake adbd: every shell line runs the fake adb script's `shell` branch
    /// (a streamed `cmd package install` its `install`), so one device state answers both paths.
    fn guest_adbd(f: &Fixture) -> sim_android::testing::FakeAdbd {
        let script = f.tools().join("adb");
        f.emulator.adbd(move |cmd, _| {
            let args: Vec<&str> = match cmd.strip_prefix("cmd package install -r ") {
                Some(_) => vec!["install", "-r", "streamed.apk"],
                None if cmd.starts_with("rm -f ") => return (Vec::new(), Vec::new(), 0),
                None => vec!["shell", cmd],
            };
            let out = std::process::Command::new("/bin/sh").arg(&script).args(args).output().expect("sh");
            (out.stdout, out.stderr, out.status.code().map_or(255, |c| c as u8))
        })
    }

    #[test]
    fn native_runs_all_but_the_probes_forward_over_the_adbd_alone() {
        let mut f = fixture("native", false);
        let adbd = guest_adbd(&f);
        let apk = f.apk();
        for (action, extra) in
            [("install", json!({"apk": apk})), ("enable", json!({})), ("status", json!({"port": 1})), ("remove", json!({}))]
        {
            let mut p = json!({"action": action, "backend": "native"});
            p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            let r = f.run(p).unwrap_or_else(|e| panic!("{action}: {e}"));
            assert_eq!(r["backend_used"], "native", "{action}: {r}");
            if action == "status" {
                assert_eq!(
                    (r["installed"].clone(), r["enabled"].clone(), r["bound"].clone()),
                    (json!(true), json!(true), json!(true)),
                    "{r}"
                );
            }
        }
        // The adb binary ran for the status probe's forward and nothing else: the rest of the log is
        // the fake adbd's guest lines (`calls` drops the two words the real log's `-s <serial>` takes,
        // so the install reads as `streamed.apk`), with no install of the host's APK path.
        let calls = f.adb.calls();
        assert_eq!(calls.first().map(String::as_str), Some("streamed.apk"), "{calls:?}");
        let tunnel: Vec<&str> = calls.iter().map(String::as_str).filter(|c| c.contains("tcp:")).collect();
        assert_eq!(tunnel, ["forward tcp:1 tcp:8765", "forward --remove tcp:1"], "{calls:?}");
        assert!(calls.iter().all(|c| !c.contains(&apk)), "{calls:?}");
        let shells = adbd.shells.lock().expect("shells").clone();
        assert!(shells.contains(&"settings get secure enabled_accessibility_services".to_owned()), "{shells:?}");
        assert!(shells.iter().any(|c| c.starts_with("cmd package install -r -S ")), "the install ran through the adbd: {shells:?}");
        assert!(shells.contains(&"pm uninstall dev.jasonpearson.automobile.ctrlproxy".to_owned()), "{shells:?}");
        // The streamed APK is the one the caller gave, and nothing was pushed for it.
        assert_eq!(*adbd.streamed.lock().expect("streamed"), [b"PK".to_vec()]);
        assert!(adbd.files.lock().expect("files").is_empty());
    }

    #[test]
    fn backends_report_the_path_that_ran() {
        let mut f = fixture("backend", true);
        let r = f.run(json!({"backend": "stock"})).expect("stock");
        assert_eq!(r["backend_used"], "stock", "{r}");
        // `auto` prefers native, and the stock emulator's adbd isn't simee's client's to claim.
        let r = f.run(json!({"backend": "auto"})).expect("auto");
        assert_eq!(r["backend_used"], "stock", "{r}");
        assert!(r["fallback_reason"].as_str().is_some_and(|s| s.contains("stock emulator")), "{r}");
        let e = f.run(json!({"backend": "native"})).expect_err("native");
        assert!(e.contains("stock emulator"), "{e}");
        let e = f.run(json!({"backend": "fast"})).expect_err("unknown");
        assert!(e.contains("backend"), "{e}");
    }

    #[test]
    fn reset_to_baseline_keeps_the_driver_enabled_and_bound() {
        let mut f = fixture("reset", true);
        let dir = sim_core::scratch::Scratch::short("sa-ctrl-reset-dir");
        let apk = f.apk();
        let reset = |f: &Fixture, action: &str| {
            let settings = crate::android_settings_provider::Stock(&f.device_adb);
            let target = crate::device_reset::AndroidTarget { adb: &f.device_adb, settings };
            crate::device_reset::run(&target, "android", "phone", &dir, &json!({"action": action}))
        };
        // The baseline is a device without CtrlProxy; installing and enabling it comes after.
        reset(&f, "capture").expect("capture");
        f.run(json!({"action": "install", "apk": apk})).expect("install");
        f.run(json!({"action": "enable"})).expect("enable");
        let out = reset(&f, "apply").expect("reset");
        assert_eq!(out["kept"], json!(["dev.jasonpearson.automobile.ctrlproxy"]), "{out}");
        let r = f.run(json!({"action": "status", "port": 1})).expect("status");
        assert_eq!((r["enabled"].clone(), r["bound"].clone(), r["state"].clone()), (json!(true), json!(true), json!("bound")), "{r}");
        assert_eq!(r["services"], json!([SERVICE]));
    }

    #[test]
    fn help_lists_android() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == "ctrlproxy")).expect("ctrlproxy");
        // iOS is listed too where the host runs its backend (macOS).
        assert!(row["platforms"].as_array().is_some_and(|p| p.contains(&json!("android"))), "{row}");
    }
}
